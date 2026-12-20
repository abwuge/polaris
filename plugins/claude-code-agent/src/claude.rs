//! Hardened Claude Code CLI (`claude --print --output-format stream-json --input-format stream-json`)
//! driver over the shared `polaris_plugin_sdk::mcp_bridge`.
//!
//! Security & isolation guarantees:
//! - Runs inside an isolated empty scratch directory (`cwd`), never the real workspace.
//! - Isolates `CLAUDE_CONFIG_DIR` with `autoMemoryEnabled: false` and `enableAllProjectMcpServers: false`.
//! - Passes `--strict-mcp-config`, `--setting-sources ""`, `--permission-mode dontAsk`,
//!   `--disallowedTools <built-ins>`, and `--allowedTools mcp__polaris__*` so every workspace,
//!   memory, and conversation action passes through Polaris's scoped MCP ledger.
use std::{
    fs,
    io::Write,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use polaris_core::{ImageAttachment, ProviderProfile};
use polaris_plugin_sdk::{
    agent::{AgentAssignment, AgentEvent},
    llm::TokenUsage,
    mcp_bridge::Server,
};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStderr, ChildStdin, ChildStdout},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{sleep_until, timeout, Instant},
};
use tokio_util::codec::{FramedRead, LinesCodec};

use crate::{
    cli::{self, TransientFailure},
    session::Origin,
    store::SessionDir,
    Config,
};

pub type Message = (String, Vec<ImageAttachment>);

/// Built-in Claude Code tools explicitly blocked so all workspace, shell, web,
/// and memory interactions go exclusively through Polaris MCP tools.
pub const DISALLOWED_BUILTIN_TOOLS: &str =
    "Bash,Edit,Write,Read,Glob,Grep,MultiEdit,NotebookEdit,NotebookRead,WebFetch,WebSearch,Task,Agent,TodoWrite,LS,Skill";

const PROGRESS_SILENCE_WINDOW: Duration = Duration::from_secs(2);
const LOST: &str = "Claude Code 会话中断，请检查 claude CLI 登录状态、API 密钥或网络连接";

enum Launch {
    Fresh,
    Gather,
    Resume(String),
    Fork(String),
}

fn effort_flag(effort: &str) -> Option<&'static str> {
    match effort {
        "low" | "light" => Some("low"),
        "medium" | "normal" => Some("medium"),
        "high" | "deep" => Some("high"),
        _ => None,
    }
}

fn format_user_frame(text: &str, images: &[ImageAttachment]) -> Result<String> {
    let content = if images.is_empty() {
        Value::String(text.to_owned())
    } else {
        let mut blocks = Vec::with_capacity(images.len() + 1);
        if !text.is_empty() {
            blocks.push(json!({"type": "text", "text": text}));
        }
        for image in images {
            blocks.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": image.mime.as_str(),
                    "data": image.data,
                }
            }));
        }
        Value::Array(blocks)
    };
    let frame = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content,
        }
    });
    Ok(format!("{frame}\n"))
}

fn parse_usage(value: &Value) -> Option<TokenUsage> {
    let usage = value.get("usage")?;
    if !usage.is_object() {
        return None;
    }
    let input = usage["input_tokens"].as_u64().unwrap_or(0);
    let cache_read = usage["cache_read_input_tokens"].as_u64();
    let cache_creation = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    let total_input = input
        .saturating_add(cache_read.unwrap_or(0))
        .saturating_add(cache_creation);
    let output = usage["output_tokens"].as_u64().unwrap_or(0);
    Some(TokenUsage {
        input_tokens: total_input.min(u32::MAX as u64) as u32,
        output_tokens: output.min(u32::MAX as u64) as u32,
        cached_input_tokens: cache_read.map(|n| n.min(u32::MAX as u64) as u32),
        embedding_tokens: 0,
    })
}

fn write_mcp_config(dir: &Path, server: &Server) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix("polaris-mcp-")
        .suffix(".json")
        .tempfile_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600));
    }
    serde_json::to_writer(&mut file, &server.mcp_config_json())?;
    file.flush()?;
    Ok(file)
}

const MAX_STDERR_BYTES: usize = 16 * 1024;
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(500);

fn spawn_stderr_drain(mut stderr: ChildStderr) -> (Arc<StdMutex<Vec<u8>>>, JoinHandle<()>) {
    let tail = Arc::new(StdMutex::new(Vec::new()));
    let buffer = tail.clone();
    let task = tokio::spawn(async move {
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut guard = buffer.lock().unwrap();
                    if n >= MAX_STDERR_BYTES {
                        guard.clear();
                        guard.extend_from_slice(&chunk[n - MAX_STDERR_BYTES..n]);
                    } else {
                        let overflow = guard.len().saturating_add(n).saturating_sub(MAX_STDERR_BYTES);
                        if overflow > 0 {
                            guard.drain(..overflow);
                        }
                        guard.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
    });
    (tail, task)
}

struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: FramedRead<ChildStdout, LinesCodec>,
    stderr_tail: Arc<StdMutex<Vec<u8>>>,
    stderr_task: Option<JoinHandle<()>>,
    close_timeout: Duration,
    write_timeout: Duration,
}

impl Process {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        config: &Config,
        session_dir: &SessionDir,
        mcp_config_path: &Path,
        has_tools: bool,
        assignment: &AgentAssignment,
        launch: &Launch,
        profile: &ProviderProfile,
        api_key: Option<&str>,
    ) -> Result<Self> {
        let mut cmd = cli::base_command(config)?;
        cmd.current_dir(session_dir.scratch_cwd())
            .env("CLAUDE_CONFIG_DIR", session_dir.claude_config_dir())
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .arg("--print")
            .arg("--verbose")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--input-format")
            .arg("stream-json")
            .arg("--model")
            .arg(&assignment.model.id)
            .arg("--system-prompt")
            .arg(&assignment.instructions)
            .arg("--mcp-config")
            .arg(mcp_config_path)
            .arg("--strict-mcp-config")
            .arg("--permission-mode")
            .arg("dontAsk")
            .arg("--setting-sources")
            .arg("user")
            .arg("--disallowedTools")
            .arg(DISALLOWED_BUILTIN_TOOLS);

        if has_tools {
            cmd.arg("--allowedTools").arg("mcp__polaris__*");
        } else {
            cmd.arg("--tools").arg("");
        }

        if let Some(effort) = effort_flag(assignment.model.effort.as_str()) {
            cmd.arg("--effort").arg(effort);
        }

        match launch {
            Launch::Resume(sid) => {
                cmd.arg("--resume").arg(sid);
            }
            Launch::Fork(parent_sid) => {
                cmd.arg("--resume").arg(parent_sid).arg("--fork-session");
            }
            Launch::Fresh | Launch::Gather => {}
        }

        if let Some(key) = api_key.filter(|k| !k.trim().is_empty()) {
            cmd.env("ANTHROPIC_API_KEY", key);
        }
        let endpoint = profile.endpoint.trim();
        if !endpoint.is_empty() {
            cmd.env("ANTHROPIC_BASE_URL", endpoint);
        }

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().context("无法启动 Claude Code CLI 进程")?;
        let stdin = child.stdin.take().context("缺少 Claude CLI stdin")?;
        let stdout = child.stdout.take().context("缺少 Claude CLI stdout")?;
        let stderr = child.stderr.take().context("缺少 Claude CLI stderr")?;
        let (stderr_tail, stderr_task) = spawn_stderr_drain(stderr);
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: FramedRead::new(stdout, LinesCodec::new_with_max_length(config.frame_bytes)),
            stderr_tail,
            stderr_task: Some(stderr_task),
            close_timeout: config.cli_close,
            write_timeout: config.write,
        })
    }

    async fn send_message(&mut self, text: &str, images: &[ImageAttachment]) -> Result<()> {
        let frame = format_user_frame(text, images)?;
        let stdin = self.stdin.as_mut().context("Claude Code 输入通道已关闭")?;
        timeout(self.write_timeout, async {
            stdin.write_all(frame.as_bytes()).await?;
            stdin.flush().await
        })
        .await
        .map_err(|_| anyhow::Error::from(TransientFailure::timeout("写入 Claude Code 消息超时")))??;
        Ok(())
    }

    async fn drain_stderr_text(&mut self) -> String {
        if let Some(mut task) = self.stderr_task.take() {
            if timeout(STDERR_DRAIN_WAIT, &mut task).await.is_err() {
                self.stderr_task = Some(task);
            }
        }
        let bytes = self.stderr_tail.lock().unwrap().clone();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    }

    async fn close(mut self) {
        drop(self.stdin.take());
        if timeout(self.close_timeout, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
        if let Some(mut task) = self.stderr_task.take() {
            if timeout(STDERR_DRAIN_WAIT, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    assignment: AgentAssignment,
    origin: Origin,
    server: &Server,
    events: &mpsc::Sender<AgentEvent>,
    mut messages: mpsc::Receiver<Message>,
    mut stop: oneshot::Receiver<()>,
    profile: &ProviderProfile,
    api_key: Option<String>,
    data_dir: &Path,
    config: &Config,
) -> Result<()> {
    let use_local_auth = api_key.as_deref().is_none_or(|k| k.trim().is_empty());
    let (session_dir, launch, publisher) = match origin {
        Origin::Collect(source) => (source.create(use_local_auth)?, Launch::Gather, Some(source)),
        Origin::Branch(source) => {
            let key = assignment
                .session_key
                .as_deref()
                .context("分叉会话缺少 session_key")?;
            let (dir, parent_sid) =
                source.fork(data_dir, key, &profile.id, &assignment.model, use_local_auth)?;
            (dir, Launch::Fork(parent_sid), None)
        }
        Origin::Independent => match assignment.session_key.as_deref() {
            Some(key) if assignment.resume => {
                let (dir, sid) =
                    SessionDir::open_resume(data_dir, key, &profile.id, use_local_auth)?;
                (dir, Launch::Resume(sid), None)
            }
            Some(key) => (
                SessionDir::open_new(data_dir, key, use_local_auth)?,
                Launch::Fresh,
                None,
            ),
            None => (
                SessionDir::open_ephemeral(use_local_auth)?,
                Launch::Fresh,
                None,
            ),
        },
    };

    let mcp_config_file = write_mcp_config(&session_dir.claude_config_dir(), server)?;
    let mut process = Process::spawn(
        config,
        &session_dir,
        mcp_config_file.path(),
        server.has_tools(),
        &assignment,
        &launch,
        profile,
        api_key.as_deref(),
    )?;

    let serving = server.serve();
    tokio::pin!(serving);

    let result = async {
        process
            .send_message(&assignment.goal, &assignment.images)
            .await?;

        let mut active_turn = true;
        let mut streamed_text_this_turn = false;
        let mut last_activity = Instant::now();
        let mut last_progress = Instant::now();
        let mut native_session_id: Option<String> = match &launch {
            Launch::Resume(sid) => Some(sid.clone()),
            _ => None,
        };

        loop {
            let idle_deadline = last_activity + config.idle;
            tokio::select! {
                biased;
                _ = &mut stop => {
                    return Ok(());
                }
                _ = server.callback_expired() => {
                    return Ok(());
                }
                served = &mut serving => {
                    return Err(served.err().unwrap_or_else(|| anyhow::anyhow!("Polaris MCP 服务意外退出")));
                }
                incoming = messages.recv(), if !active_turn => {
                    match incoming {
                        Some((text, images)) => {
                            process.send_message(&text, &images).await?;
                            active_turn = true;
                            streamed_text_this_turn = false;
                            last_activity = Instant::now();
                            last_progress = last_activity;
                        }
                        None => return Ok(()),
                    }
                }
                _ = sleep_until(idle_deadline), if active_turn => {
                    if !server.awaiting_host() {
                        return Err(TransientFailure::timeout("等待 Claude Code 响应超时").into());
                    }
                    last_activity = Instant::now();
                }
                line = process.stdout.next() => {
                    let Some(line) = line else {
                        if active_turn {
                            let stderr = process.drain_stderr_text().await;
                            if !stderr.is_empty() {
                                if let Some(transient) = cli::classify_error_text(&stderr) {
                                    return Err(transient.into());
                                }
                                let snippet: String = stderr.chars().take(600).collect();
                                bail!("{LOST}（{snippet}）");
                            }
                            return Err(TransientFailure::interrupted(LOST).into());
                        }
                        return Ok(());
                    };
                    let line = line.context("读取 Claude Code 输出流失败")?;
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    last_activity = Instant::now();

                    if let Some(sid) = frame.get("session_id").and_then(Value::as_str) {
                        if !sid.is_empty() && native_session_id.as_deref() != Some(sid) {
                            native_session_id = Some(sid.to_owned());
                            session_dir.save_session(sid, &profile.id, &assignment.model.id)?;
                        }
                    }

                    match frame.get("type").and_then(Value::as_str) {
                        Some("system") => {}
                        Some("stream_event") => {
                            let event = &frame["event"];
                            let delta = &event["delta"];
                            match delta.get("type").and_then(Value::as_str) {
                                Some("text_delta") => {
                                    if let Some(text) = delta["text"].as_str().filter(|s| !s.is_empty()) {
                                        streamed_text_this_turn = true;
                                        last_progress = Instant::now();
                                        let _ = events.send(AgentEvent::Text(text.to_owned())).await;
                                    }
                                }
                                Some("thinking_delta") => {
                                    if last_progress.elapsed() >= PROGRESS_SILENCE_WINDOW {
                                        last_progress = Instant::now();
                                        let _ = events.send(AgentEvent::Progress).await;
                                    }
                                }
                                _ => {}
                            }
                        }
                        Some("assistant") => {
                            if let Some(blocks) = frame["message"]["content"].as_array() {
                                for block in blocks {
                                    match block.get("type").and_then(Value::as_str) {
                                        Some("text") if !streamed_text_this_turn => {
                                            if let Some(text) = block["text"].as_str().filter(|s| !s.is_empty()) {
                                                last_progress = Instant::now();
                                                let _ = events.send(AgentEvent::Text(text.to_owned())).await;
                                            }
                                        }
                                        Some("thinking") => {
                                            if last_progress.elapsed() >= PROGRESS_SILENCE_WINDOW {
                                                last_progress = Instant::now();
                                                let _ = events.send(AgentEvent::Progress).await;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        Some("result") => {
                            let is_error = frame["is_error"].as_bool().unwrap_or(false)
                                || frame["subtype"].as_str().is_some_and(|s| s.starts_with("error"));
                            if is_error {
                                let detail = frame["result"]
                                    .as_str()
                                    .or_else(|| frame["error"].as_str())
                                    .unwrap_or("Claude Code 执行失败");
                                if let Some(transient) = cli::classify_error_text(detail) {
                                    return Err(transient.into());
                                }
                                bail!("{detail}");
                            }
                            if let Some(source) = &publisher {
                                let sid = native_session_id
                                    .clone()
                                    .context("Claude Code 共同调查未返回原生会话标识")?;
                                source.publish(sid, profile.id.clone(), &assignment.model)?;
                            }
                            let usage = parse_usage(&frame);
                            active_turn = false;
                            streamed_text_this_turn = false;
                            let _ = events.send(AgentEvent::Finished { usage }).await;
                            if publisher.is_some() {
                                return Ok(());
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    .await;

    process.close().await;
    drop(mcp_config_file);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_result_usage_including_cached_tokens() {
        let frame = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "usage": {
                "input_tokens": 120,
                "cache_read_input_tokens": 80,
                "cache_creation_input_tokens": 20,
                "output_tokens": 45
            }
        });
        let usage = parse_usage(&frame).unwrap();
        assert_eq!(usage.input_tokens, 220);
        assert_eq!(usage.output_tokens, 45);
        assert_eq!(usage.cached_input_tokens, Some(80));
    }

    #[test]
    fn formats_multimodal_user_frame_for_stream_json() {
        let frame = format_user_frame("hello", &[]).unwrap();
        let parsed: Value = serde_json::from_str(frame.trim()).unwrap();
        assert_eq!(parsed["type"], "user");
        assert_eq!(parsed["message"]["role"], "user");
        assert_eq!(parsed["message"]["content"], "hello");
    }
}
