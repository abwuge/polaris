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
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600));
    }
    serde_json::to_writer(&mut file, &server.mcp_config_json())?;
    file.flush()?;
    Ok(file)
}

fn extract_result_error(frame: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for field in ["result", "error"] {
        if let Some(s) = frame
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !parts.iter().any(|p| p == s) {
                parts.push(s.to_owned());
            }
        }
    }
    if let Some(errors) = frame.get("errors").and_then(Value::as_array) {
        for item in errors {
            let text = item
                .as_str()
                .or_else(|| item.get("message").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(s) = text {
                if !parts.iter().any(|p| p == s) {
                    parts.push(s.to_owned());
                }
            }
        }
    }
    if parts.is_empty() {
        "Claude Code 执行失败".to_owned()
    } else {
        parts.join("; ")
    }
}

struct TurnStreamState {
    streamed_text_this_message: bool,
    emitted_text_this_turn: bool,
    last_progress: Instant,
}

impl TurnStreamState {
    fn new(now: Instant) -> Self {
        Self {
            streamed_text_this_message: false,
            emitted_text_this_turn: false,
            last_progress: now,
        }
    }

    fn reset_turn(&mut self, now: Instant) {
        self.streamed_text_this_message = false;
        self.emitted_text_this_turn = false;
        self.last_progress = now;
    }

    fn maybe_progress(&mut self, now: Instant) -> Option<AgentEvent> {
        if now.saturating_duration_since(self.last_progress) >= PROGRESS_SILENCE_WINDOW {
            self.last_progress = now;
            Some(AgentEvent::Progress)
        } else {
            None
        }
    }

    fn handle_stream_event(&mut self, frame: &Value, now: Instant) -> Option<AgentEvent> {
        let event = &frame["event"];
        if matches!(
            event.get("type").and_then(Value::as_str),
            Some("message_start" | "message_stop")
        ) {
            self.streamed_text_this_message = false;
            return None;
        }
        let delta = &event["delta"];
        match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => {
                let text = delta["text"].as_str().filter(|s| !s.is_empty())?;
                self.streamed_text_this_message = true;
                self.emitted_text_this_turn = true;
                self.last_progress = now;
                Some(AgentEvent::Text(text.to_owned()))
            }
            Some("thinking_delta" | "input_json_delta") => self.maybe_progress(now),
            _ => None,
        }
    }

    fn handle_assistant(&mut self, frame: &Value, now: Instant) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        if let Some(blocks) = frame["message"]["content"].as_array() {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") if !self.streamed_text_this_message => {
                        if let Some(text) = block["text"].as_str().filter(|s| !s.is_empty()) {
                            self.emitted_text_this_turn = true;
                            self.last_progress = now;
                            out.push(AgentEvent::Text(text.to_owned()));
                        }
                    }
                    Some("thinking" | "tool_use") => {
                        if let Some(ev) = self.maybe_progress(now) {
                            out.push(ev);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.streamed_text_this_message = false;
        out
    }

    fn handle_result_fallback(&mut self, frame: &Value, now: Instant) -> Option<AgentEvent> {
        if self.emitted_text_this_turn {
            return None;
        }
        let text = frame["result"].as_str().filter(|s| !s.is_empty())?;
        self.emitted_text_this_turn = true;
        self.last_progress = now;
        Some(AgentEvent::Text(text.to_owned()))
    }
}

struct DeferredPublish {
    session_id: String,
    usage: Option<TokenUsage>,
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
            .arg("--include-partial-messages")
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
    if stop.try_recv().is_ok() {
        return Ok(());
    }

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

    // Place the ephemeral MCP bearer config outside `claude_config_dir()` so shared-profile
    // forks can never copy the scout's bearer token or race with `drop(mcp_config_file)`.
    let mcp_config_file = write_mcp_config(session_dir.root(), server)?;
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

    let result: Result<Option<DeferredPublish>> = async {
        process
            .send_message(&assignment.goal, &assignment.images)
            .await?;

        let now = Instant::now();
        let mut active_turn = true;
        let mut stream_state = TurnStreamState::new(now);
        let mut last_activity = now;
        let mut native_session_id: Option<String> = match &launch {
            Launch::Resume(sid) => Some(sid.clone()),
            _ => None,
        };

        loop {
            let idle_deadline = last_activity + config.idle;
            tokio::select! {
                biased;
                _ = &mut stop => {
                    return Ok(None);
                }
                _ = server.callback_expired() => {
                    return Ok(None);
                }
                served = &mut serving => {
                    return Err(served.err().unwrap_or_else(|| anyhow::anyhow!("Polaris MCP 服务意外退出")));
                }
                incoming = messages.recv(), if !active_turn => {
                    match incoming {
                        Some((text, images)) => {
                            process.send_message(&text, &images).await?;
                            let now = Instant::now();
                            active_turn = true;
                            stream_state.reset_turn(now);
                            last_activity = now;
                        }
                        None => return Ok(None),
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
                        return Ok(None);
                    };
                    let line = line.context("读取 Claude Code 输出流失败")?;
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    let now = Instant::now();
                    last_activity = now;

                    if let Some(sid) = frame.get("session_id").and_then(Value::as_str) {
                        if !sid.is_empty() && native_session_id.as_deref() != Some(sid) {
                            native_session_id = Some(sid.to_owned());
                            session_dir.save_session(sid, &profile.id, &assignment.model.id)?;
                        }
                    }

                    match frame.get("type").and_then(Value::as_str) {
                        Some("system") => {}
                        Some("stream_event") => {
                            if let Some(event) = stream_state.handle_stream_event(&frame, now) {
                                let _ = events.send(event).await;
                            }
                        }
                        Some("assistant") => {
                            for event in stream_state.handle_assistant(&frame, now) {
                                let _ = events.send(event).await;
                            }
                        }
                        Some("result") => {
                            let is_error = frame["is_error"].as_bool().unwrap_or(false)
                                || frame["subtype"].as_str().is_some_and(|s| s.starts_with("error"));
                            if is_error {
                                let detail = extract_result_error(&frame);
                                if let Some(transient) = cli::classify_error_text(&detail) {
                                    return Err(transient.into());
                                }
                                bail!("{detail}");
                            }
                            if let Some(event) = stream_state.handle_result_fallback(&frame, now) {
                                let _ = events.send(event).await;
                            }
                            let usage = parse_usage(&frame);
                            active_turn = false;
                            stream_state.reset_turn(now);
                            if publisher.is_some() {
                                let sid = native_session_id
                                    .clone()
                                    .context("Claude Code 共同调查未返回原生会话标识")?;
                                return Ok(Some(DeferredPublish {
                                    session_id: sid,
                                    usage,
                                }));
                            }
                            let _ = events.send(AgentEvent::Finished { usage }).await;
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
    if let Some(deferred) = result? {
        if let Some(source) = publisher {
            source.publish(deferred.session_id, profile.id.clone(), &assignment.model)?;
        }
        let _ = events
            .send(AgentEvent::Finished {
                usage: deferred.usage,
            })
            .await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_plugin_sdk::llm::TransientKind;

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

    #[test]
    fn stream_state_resets_per_assistant_message_emits_fallback_and_throttles_tool_progress() {
        let t0 = Instant::now();
        let mut state = TurnStreamState::new(t0);

        // 1. First message streams text_delta -> emitted; matching assistant block is deduplicated.
        let delta1 = json!({
            "type": "stream_event",
            "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "part1"}}
        });
        assert!(matches!(
            state.handle_stream_event(&delta1, t0),
            Some(AgentEvent::Text(ref s)) if s == "part1"
        ));
        let assistant1 = json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "part1"}]}
        });
        assert!(state.handle_assistant(&assistant1, t0).is_empty());

        // 2. Tool input delta within silence window is throttled; past window emits Progress.
        let input_delta = json!({
            "type": "stream_event",
            "event": {"type": "content_block_delta", "delta": {"type": "input_json_delta", "partial_json": "{\"a\":1}"}}
        });
        assert!(state.handle_stream_event(&input_delta, t0 + Duration::from_secs(1)).is_none());
        assert!(matches!(
            state.handle_stream_event(&input_delta, t0 + Duration::from_secs(3)),
            Some(AgentEvent::Progress)
        ));

        // 3. Tool use block in assistant also emits throttled Progress.
        let tool_use_msg = json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "name": "mcp__polaris__read", "input": {}}]}
        });
        assert!(state
            .handle_assistant(&tool_use_msg, t0 + Duration::from_secs(4))
            .is_empty());
        let progress_events = state.handle_assistant(&tool_use_msg, t0 + Duration::from_secs(6));
        assert_eq!(progress_events.len(), 1);
        assert!(matches!(progress_events[0], AgentEvent::Progress));

        // 4. Subsequent assistant message after tool call (without text_delta) must NOT be swallowed.
        let assistant2 = json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "part2"}]}
        });
        let events2 = state.handle_assistant(&assistant2, t0 + Duration::from_secs(7));
        assert_eq!(events2.len(), 1);
        assert!(matches!(events2[0], AgentEvent::Text(ref s) if s == "part2"));

        // 5. Result fallback must NOT fire since text was already emitted this turn.
        let result_frame = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "summary"
        });
        assert!(state
            .handle_result_fallback(&result_frame, t0 + Duration::from_secs(8))
            .is_none());

        // 6. On a fresh turn with no text_delta or assistant text, result fallback MUST emit.
        state.reset_turn(t0 + Duration::from_secs(9));
        let stop_ev = json!({"type": "stream_event", "event": {"type": "message_stop"}});
        assert!(state
            .handle_stream_event(&stop_ev, t0 + Duration::from_secs(9))
            .is_none());
        assert!(matches!(
            state.handle_result_fallback(&result_frame, t0 + Duration::from_secs(10)),
            Some(AgentEvent::Text(ref s)) if s == "summary"
        ));
    }

    #[test]
    fn extracts_result_errors_array_and_preserves_transient_classification() {
        let frame = json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": [
                "HTTP 503 Service Unavailable",
                {"message": "upstream proxy busy"}
            ]
        });
        let detail = extract_result_error(&frame);
        assert_eq!(detail, "HTTP 503 Service Unavailable; upstream proxy busy");
        assert_eq!(
            cli::classify_error_text(&detail).unwrap().kind,
            TransientKind::Http(503)
        );
    }
}
