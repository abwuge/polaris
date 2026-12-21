//! One unmodified agy ACP process owns one assignment and its follow-ups.
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use futures_util::StreamExt;
use polaris_core::{ImageAttachment, ModelOption, ReasoningEffort};
use polaris_plugin_sdk::{
    agent::{AgentAssignment, AgentEvent},
    llm::{ModelId, TokenUsage},
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin, ChildStdout},
    sync::{mpsc, oneshot},
    time::{sleep_until, timeout, Instant},
};
use tokio_util::codec::{FramedRead, LinesCodec};

use crate::{
    cli::{self, TransientFailure},
    mcp::Server,
    session::Origin,
    store::SessionDir,
    Config,
};

enum Launch {
    Fresh,
    Gather,
    Resume(String),
    Fork(String),
}

const LOST: &str = "Antigravity 会话中断，请检查 agy 登录和网络连接";
const MODE: &str = "Antigravity 会话未保持默认权限模式，已停止任务";
const PROTOCOL: &str = "当前 agy 未提供所需的 ACP 功能，请更新 Antigravity CLI";
const MODEL_CATALOG_UNAVAILABLE: &str = "无法获取 Antigravity 模型列表，请检查网络连接";
pub type Message = (String, Vec<ImageAttachment>);

struct DirRollback {
    path: Option<PathBuf>,
}

impl DirRollback {
    fn arm(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarmed() -> Self {
        Self { path: None }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for DirRollback {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn finalize_session_dir(
    session_dir: Option<&SessionDir>,
    publisher: Option<std::sync::Arc<crate::store::SharedProfile>>,
    session_id: &str,
    closed: bool,
    result_ok: bool,
) -> Result<()> {
    if closed && result_ok {
        if let Some(dir) = session_dir {
            let meta = dir.seal(session_id)?;
            if let Some(source) = publisher {
                source.publish(meta)?;
            }
        }
    }
    Ok(())
}

pub async fn models(config: &Config) -> Result<Vec<ModelOption>> {
    timeout(config.open, async {
        let (mut client, options) = Client::open(config, "", None, None, Launch::Fresh).await?;
        let catalog = client.catalog(&options).await;
        client.close(false).await;
        catalog
    })
    .await
    .map_err(|_| anyhow::Error::from(TransientFailure::timeout("读取 Antigravity 模型列表超时")))?
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    assignment: AgentAssignment,
    origin: Origin,
    server: &Server,
    events: &mpsc::Sender<AgentEvent>,
    mut messages: mpsc::Receiver<Message>,
    mut stop: oneshot::Receiver<()>,
    email: &str,
    data_dir: &Path,
    profile_id: &str,
) -> Result<()> {
    // A branch needs the common profile only while making its local copy.
    // Only the collector retains a handle for publishing the sealed manifest.
    let (session_dir, launch, publisher) = match origin {
        Origin::Collect(source) => (Some(source.create(profile_id, email)?), Launch::Gather, Some(source)),
        Origin::Branch(source) => {
            let key = assignment.session_key.as_deref().context(PROTOCOL)?;
            let (dir, parent) = source.fork(data_dir, key, profile_id, email, &assignment.model)?;
            (Some(dir), Launch::Fork(parent), None)
        }
        Origin::Independent => match assignment.session_key.as_deref() {
            Some(key) if assignment.resume => {
                let (dir, sid) = SessionDir::open_resume(data_dir, key, profile_id, email)?;
                (Some(dir), Launch::Resume(sid), None)
            }
            Some(key) => (
                Some(SessionDir::open_new(data_dir, key, profile_id, email)?),
                Launch::Fresh,
                None,
            ),
            None => (None, Launch::Fresh, None),
        },
    };
    let mut rollback = match (&launch, &session_dir) {
        (Launch::Fork(_) | Launch::Fresh, Some(dir)) => DirRollback::arm(dir.root_path().to_owned()),
        _ => DirRollback::disarmed(),
    };
    let gather = publisher.is_some();
    let config = server.config();
    let opening = timeout(config.open, async {
        cli::verify(email, config).await?;
        let (mut client, options) = Client::open(
            config,
            &assignment.instructions,
            Some(server),
            session_dir.as_ref(),
            launch,
        )
        .await?;
        let setup = async {
            client.bind(options, &assignment.model).await?;
            cli::verify(email, config).await?;
            server.bind(&client.session)?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(err) = setup {
            client.close(false).await;
            return Err(err);
        }
        if !assignment.resume {
            if let Some(dir) = &session_dir {
                dir.record_opened(&client.session)?;
            }
        }
        Ok::<_, anyhow::Error>(client)
    });
    // Revoke the endpoint, including outstanding callbacks, before waiting
    // for a cooperative ACP shutdown.
    let mut client;
    let result = {
        let serving = server.serve();
        tokio::pin!(serving);
        client = tokio::select! {
            biased;
            _ = &mut stop => return Ok(()),
            result = &mut serving => return result,
            response = opening => match response {
                Ok(result) => result?,
                Err(_) => return Err(TransientFailure::timeout("启动 Antigravity 会话超时").into()),
            },
        };
        rollback.disarm();
        tokio::select! {
            biased;
            _ = stop => Ok(None),
            // If agy cancels or times out an in-flight MCP tool call while the
            // host is still executing it, cancel the tainted turn immediately
            // and seal the profile so Polaris can resume cleanly with the real
            // tool observation once execution finishes.
            _ = server.callback_expired() => Ok(None),
            result = &mut serving => result.map(|_| None),
            result = client.drive(assignment, server, events, &mut messages, gather) => result,
        }
    };
    let session_id = client.session.clone();
    let closed = client.close(!gather).await;
    if gather {
        ensure!(closed, "公共会话未正常关闭");
    }
    finalize_session_dir(
        session_dir.as_ref(),
        publisher,
        &session_id,
        closed,
        result.is_ok(),
    )?;
    // Publish readiness only after the native process has exited and the
    // read-only checkpoint has a complete, verifiable manifest.
    if let Some(finished) = result? {
        events.send(finished).await?;
    }
    Ok(())
}

struct Client<'a> {
    config: &'a Config,
    child: Child,
    stdin: ChildStdin,
    stdout: FramedRead<ChildStdout, LinesCodec>,
    _dir: TempDir,
    session: String,
    next_id: u64,
    images: bool,
}

impl<'a> Client<'a> {
    async fn open(
        config: &'a Config,
        instructions: &str,
        server: Option<&Server>,
        session_dir: Option<&SessionDir>,
        launch: Launch,
    ) -> Result<(Self, Value)> {
        let profile_dir = session_dir.map(SessionDir::profile_path);
        let (mut command, dir) = cli::acp(instructions, profile_dir)?;
        let cwd = command
            .as_std()
            .get_current_dir()
            .context("会话工作目录缺失")?
            .to_owned();
        let mut child = command.spawn().context("启动 agy acp 失败")?;
        if let Launch::Resume(sid) = &launch {
            if let Some(session_dir) = session_dir {
                session_dir.mark_unclean(sid)?;
            }
        }
        let mut client = Self {
            config,
            stdin: child.stdin.take().context(LOST)?,
            stdout: FramedRead::new(
                child.stdout.take().context(LOST)?,
                LinesCodec::new_with_max_length(config.frame_bytes),
            ),
            child,
            _dir: dir,
            session: String::new(),
            next_id: 0,
            images: false,
        };
        let hello = client
            .call(
                "initialize",
                json!({
                    "protocolVersion":1, "clientCapabilities":{},
                    "clientInfo":{"name":"polaris","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        ensure!(hello["protocolVersion"] == 1, PROTOCOL);
        let capabilities = &hello["agentCapabilities"];
        client.images = capabilities["promptCapabilities"]["image"] == true;
        let servers = server.map_or_else(|| json!([]), Server::servers);
        ensure!(
            servers == json!([]) || capabilities["mcpCapabilities"]["http"] == true,
            PROTOCOL
        );
        let supports = |name: &str| {
            ["sessionCapabilities", "session_capabilities"].iter()
                .any(|key| capabilities[*key][name].is_object())
        };
        if matches!(launch, Launch::Fork(_) | Launch::Gather) {
            ensure!(supports("fork"), PROTOCOL);
        }
        let mut params = json!({"cwd":cwd, "mcpServers":servers});
        let method = match &launch {
            Launch::Fresh | Launch::Gather => "session/new",
            Launch::Resume(sid) => {
                ensure!(supports("resume"), PROTOCOL);
                params["sessionId"] = json!(sid);
                "session/resume"
            }
            Launch::Fork(sid) => {
                params["sessionId"] = json!(sid);
                "session/fork"
            }
        };
        let opened = client.call(method, params).await?;
        let returned = opened["sessionId"].as_str().filter(|s| !s.is_empty());
        client.session = match launch {
            Launch::Resume(sid) => {
                ensure!(returned.is_none_or(|r| r == sid), PROTOCOL);
                sid
            }
            Launch::Fork(source) => {
                let id = returned.context(PROTOCOL)?;
                ensure!(id != source, "分叉会话必须具有独立标识");
                id.to_owned()
            }
            _ => returned.context(PROTOCOL)?.to_owned(),
        };
        Ok((client, opened))
    }

    async fn catalog(&mut self, initial: &Value) -> Result<Vec<ModelOption>> {
        let selection = match model_selection(initial) {
            ModelSelection::Available(selection) => selection,
            ModelSelection::Unavailable => {
                return Err(TransientFailure::connection(MODEL_CATALOG_UNAVAILABLE).into());
            }
            ModelSelection::InvalidProtocol => bail!(PROTOCOL),
        };
        let mut catalog = Vec::new();
        for model in selection["options"].as_array().context(PROTOCOL)? {
            let id = model["value"].as_str().context(PROTOCOL)?;
            let entry = if selection["currentValue"] == id {
                model_option(model, initial)
            } else {
                model_option(model, &self.set("model", id).await?)
            };
            if let Some(entry) = entry {
                catalog.push(entry);
            }
        }
        ensure!(
            !catalog.is_empty(),
            "此 Google 账号没有可选择思考强度的模型"
        );
        catalog.sort_by_key(|model| selection["currentValue"] != model.id);
        Ok(catalog)
    }

    async fn bind(&mut self, mut options: Value, model: &ModelId) -> Result<()> {
        // session/new and each setter return the full selection. Even setting
        // the current value in agy queues another asynchronous config snapshot.
        // Avoid that race without ignoring any changes during the assignment.
        match model_selection(&options) {
            ModelSelection::Available(_) => {}
            ModelSelection::Unavailable => {
                return Err(TransientFailure::connection(MODEL_CATALOG_UNAVAILABLE).into());
            }
            ModelSelection::InvalidProtocol => bail!(PROTOCOL),
        }
        ensure!(
            available(&options, "model", &model.id),
            "当前 Antigravity 账号未提供所选模型，请刷新模型列表"
        );
        if !selected(&options, "model", &model.id) {
            options = self.set("model", &model.id).await?;
        }
        ensure!(selected(&options, "mode", "default"), MODE);
        let effort = model.effort.as_str();
        ensure!(
            available(&options, "thought_level", effort),
            "当前 Antigravity 模型未提供所选思考强度，请刷新模型列表"
        );
        if !selected(&options, "thought_level", effort) {
            options = self.set("thought_level", effort).await?;
        }
        check_binding(&options, model)
    }

    async fn set(&mut self, key: &str, value: &str) -> Result<Value> {
        let result = self
            .call(
                "session/set_config_option",
                json!({
                    "sessionId":self.session, "configId":key, "value":value
                }),
            )
            .await?;
        if key == "model" && matches!(model_selection(&result), ModelSelection::Unavailable) {
            return Err(TransientFailure::connection(MODEL_CATALOG_UNAVAILABLE).into());
        }
        if !selected(&result, key, value) {
            match key {
                "model" => bail!("Antigravity 未确认所选模型，请刷新模型列表"),
                _ => bail!("Antigravity 未确认所选思考强度，请刷新模型列表"),
            }
        }
        Ok(result)
    }

    async fn write(&mut self, frame: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(b'\n');
        match timeout(self.config.write, self.stdin.write_all(&bytes)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(TransientFailure::interrupted_stream(LOST).into()),
        }
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        self.write(json!({"jsonrpc":"2.0","id":self.next_id,"method":method,"params":params}))
            .await?;
        Ok(self.next_id)
    }

    async fn read(&mut self) -> Result<Value> {
        let line = match self.stdout.next().await {
            Some(Ok(line)) => line,
            Some(Err(_)) | None => return Err(TransientFailure::interrupted_stream(LOST).into()),
        };
        serde_json::from_str(&line).context("agy 返回无效 ACP 数据")
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params).await?;
        loop {
            let mut frame = self.read().await?;
            if frame.get("method").is_some() {
                self.answer(&frame, None).await?;
            } else if frame["id"] == id {
                check_error(&frame, method)?;
                return Ok(frame["result"].take());
            }
        }
    }

    async fn answer(&mut self, request: &Value, server: Option<&Server>) -> Result<()> {
        let Some(id) = request.get("id") else {
            return Ok(());
        };
        let mut response = json!({"jsonrpc":"2.0","id":id});
        if request["method"] == "session/request_permission" {
            let params = &request["params"];
            let allow = server.is_some_and(|s| s.permits(params));
            response["result"] = permission(params, allow);
        } else {
            response["error"] = json!({"code":-32601,"message":"Method not found"});
        }
        self.write(response).await
    }

    async fn prompt(&mut self, text: String, images: Vec<ImageAttachment>) -> Result<u64> {
        ensure!(images.is_empty() || self.images, "当前 agy 不支持图片输入");
        let mut prompt = vec![json!({"type":"text","text":text})];
        for image in images {
            prompt.push(json!({"type":"image", "mimeType":image.mime.as_str(), "data":image.data}));
        }
        self.send(
            "session/prompt",
            json!({"sessionId":self.session,"prompt":prompt}),
        )
        .await
    }

    async fn drive(
        &mut self,
        assignment: AgentAssignment,
        server: &Server,
        events: &mpsc::Sender<AgentEvent>,
        messages: &mut mpsc::Receiver<Message>,
        gather: bool,
    ) -> Result<Option<AgentEvent>> {
        let first = self.prompt(assignment.goal, assignment.images).await?;
        let mut prompts = HashSet::from([first]);
        let mut usage: Option<TokenUsage> = None;
        let mut warning = WarningBuffer::default();
        let mut progress = Instant::now();
        let mut last_progress_emit = Instant::now();
        let progress_interval = std::time::Duration::from_secs(2);
        loop {
            let frame = tokio::select! {
                biased;
                message = messages.recv() => {
                    let Some((text, images)) = message else { return Ok(None) };
                    let id = self.prompt(text, images).await?;
                    prompts.insert(id);
                    progress = Instant::now();
                    last_progress_emit = Instant::now();
                    continue;
                }
                _ = sleep_until(progress + self.config.idle), if !prompts.is_empty() => {
                    // CLI quota retries can otherwise keep returning empty
                    // polls indefinitely. Host tools have their own deadlines.
                    if !server.awaiting_host() {
                        return Err(TransientFailure::timeout(format!(
                            "Antigravity {} 秒没有返回进度，请检查额度和网络连接",
                            self.config.idle.as_secs()
                        ))
                        .into());
                    }
                    progress = Instant::now();
                    continue;
                }
                frame = self.read() => frame?,
            };
            if frame["method"] == "session/update" {
                let params = &frame["params"];
                if params["sessionId"] != self.session {
                    continue;
                }
                let update = &params["update"];
                match update["sessionUpdate"].as_str() {
                    Some("agent_message_chunk") => {
                        progress = Instant::now();
                        last_progress_emit = Instant::now();
                        if let Some(text) = update["content"]["text"].as_str() {
                            // agy may place a provider diagnostic (including
                            // raw request details) in a normal text event.
                            if let Some(flushed) = warning.push(text)? {
                                events.send(AgentEvent::Text(flushed)).await?;
                            }
                        }
                    }
                    Some("tool_call") => {
                        if let Some(flushed) = warning.flush()? {
                            events.send(AgentEvent::Text(flushed)).await?;
                        }
                        progress = Instant::now();
                        last_progress_emit = Instant::now();
                    }
                    Some("agent_thought_chunk" | "tool_call_update") => {
                        progress = Instant::now();
                        if last_progress_emit.elapsed() >= progress_interval {
                            last_progress_emit = Instant::now();
                            events.send(AgentEvent::Progress).await?;
                        }
                    }
                    Some("config_option_update") => check_binding(update, &assignment.model)?,
                    _ => {}
                }
            } else if frame.get("method").is_some() {
                self.answer(&frame, Some(server)).await?;
            } else if frame["id"].as_u64().is_some_and(|id| prompts.remove(&id)) {
                check_error(&frame, "session/prompt")?;
                let response = &frame["result"];
                if let Some(delta) = token_usage(&response["usage"]) {
                    usage.get_or_insert_default().add(delta);
                }
                // Steering a running turn can resolve the previous request
                // before the new request has executed any of its tools.
                if !prompts.is_empty() {
                    continue;
                }
                match response["stopReason"].as_str() {
                    Some("end_turn") => {}
                    Some("cancelled") => bail!("Antigravity 已取消任务"),
                    Some("max_tokens" | "max_turn_requests") => {
                        bail!("Antigravity 达到本轮生成上限")
                    }
                    _ => bail!("Antigravity 未完成本轮任务"),
                }
                if let Some(flushed) = warning.flush()? {
                    events.send(AgentEvent::Text(flushed)).await?;
                }
                let finished = AgentEvent::Finished { usage: usage.take() };
                if gather {
                    return Ok(Some(finished));
                }
                events.send(finished).await?;
            }
        }
    }

    async fn close(mut self, cancel: bool) -> bool {
        let result = timeout(self.config.acp_close, async move {
            if cancel {
                self.write(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}})).await?;
            }
            self.call("session/close", json!({"sessionId":self.session})).await?;
            drop(self.stdin);
            ensure!(self.child.wait().await?.success(), LOST);
            Ok::<(), anyhow::Error>(())
        }).await;
        // kill_on_drop covers a stalled close or a cancelled handshake.
        matches!(result, Ok(Ok(())))
    }
}

const GRPC_STATUS_PREFIXES: &[&str] = &[
    "CANCELLED",
    "UNKNOWN",
    "INVALID_ARGUMENT",
    "DEADLINE_EXCEEDED",
    "NOT_FOUND",
    "ALREADY_EXISTS",
    "PERMISSION_DENIED",
    "RESOURCE_EXHAUSTED",
    "FAILED_PRECONDITION",
    "ABORTED",
    "OUT_OF_RANGE",
    "UNIMPLEMENTED",
    "INTERNAL",
    "UNAVAILABLE",
    "DATA_LOSS",
    "UNAUTHENTICATED",
];

const STATIC_DIAGNOSTIC_PREFIXES: &[&str] = &[
    "agent executor error",
    "API error",
    "invalid agent configuration",
];

const MAX_PENDING_WARNING_BYTES: usize = 96;

enum WarningMatch {
    Diagnostic(anyhow::Error),
    Pending,
    PlainText,
}

#[derive(Default)]
struct WarningBuffer {
    buf: String,
}

impl WarningBuffer {
    fn push(&mut self, chunk: &str) -> Result<Option<String>> {
        if self.buf.is_empty() && !chunk.trim_start().starts_with('⚠') {
            return Ok(Some(chunk.to_owned()));
        }
        self.buf.push_str(chunk);
        match classify_warning(&self.buf, false) {
            WarningMatch::Diagnostic(err) => Err(err),
            WarningMatch::Pending => Ok(None),
            WarningMatch::PlainText => Ok(Some(std::mem::take(&mut self.buf))),
        }
    }

    fn flush(&mut self) -> Result<Option<String>> {
        if self.buf.is_empty() {
            return Ok(None);
        }
        if let Some(err) = cli_warning(&self.buf) {
            return Err(err);
        }
        Ok(Some(std::mem::take(&mut self.buf)))
    }
}

fn has_status_code(text: &str, code: &str) -> bool {
    let bytes = text.as_bytes();
    let needle = code.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = text[start..].find(code) {
        let abs = start + pos;
        let before_ok = abs == 0 || !bytes[abs - 1].is_ascii_digit();
        let after = abs + needle.len();
        let after_ok = after == bytes.len() || !bytes[after].is_ascii_digit();
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn diagnostic_error(message: &str) -> anyhow::Error {
    if message.contains("RESOURCE_EXHAUSTED") || has_status_code(message, "429") {
        TransientFailure::rate_limited(
            "Antigravity 暂时限流，请在“模型与账号”查看可用额度和恢复时间",
        )
        .into()
    } else if message.contains("UNAUTHENTICATED") || has_status_code(message, "401") {
        anyhow::anyhow!("Antigravity 登录已失效，请重新连接 Google 账号")
    } else if message.contains("DEADLINE_EXCEEDED") || has_status_code(message, "504") {
        TransientFailure::timeout("Antigravity 请求超时，请稍后重试").into()
    } else if cli::looks_like_connection_error(message)
        || message.contains("UNAVAILABLE")
        || has_status_code(message, "502")
        || has_status_code(message, "503")
    {
        TransientFailure::connection("Antigravity 网络连接异常，请检查网络连接").into()
    } else if message.starts_with("invalid agent configuration") {
        anyhow::anyhow!("Antigravity 代理配置无效，请检查 agy 配置后重试")
    } else if message.contains("INVALID_ARGUMENT")
        || message.contains("FAILED_PRECONDITION")
        || message.contains("OUT_OF_RANGE")
        || message.contains("PERMISSION_DENIED")
        || message.contains("NOT_FOUND")
        || message.contains("UNIMPLEMENTED")
        || has_status_code(message, "400")
        || has_status_code(message, "403")
        || has_status_code(message, "404")
    {
        anyhow::anyhow!("Antigravity 请求被拒绝或参数无效，请检查输入内容、模型与账号状态")
    } else {
        TransientFailure::upstream(
            "Antigravity 未完成本轮任务，请检查额度、登录状态和网络连接",
        )
        .into()
    }
}

fn classify_http_status(rest: &str, final_flush: bool) -> Option<bool> {
    if let Some(after) = rest.strip_prefix("HTTP ") {
        let bytes = after.as_bytes();
        if bytes.len() >= 3 {
            if matches!(bytes[0], b'4' | b'5')
                && bytes[1].is_ascii_digit()
                && bytes[2].is_ascii_digit()
            {
                if bytes.len() == 3 {
                    return Some(final_flush);
                }
                if matches!(bytes[3], b':' | b' ' | b'(' | b'\r' | b'\n') {
                    return Some(true);
                }
            }
            return None;
        }
        if !final_flush
            && bytes.iter().all(|b| b.is_ascii_digit())
            && (bytes.is_empty() || matches!(bytes[0], b'4' | b'5'))
        {
            return Some(false);
        }
        return None;
    }
    if !final_flush && "HTTP ".starts_with(rest) {
        return Some(false);
    }
    None
}

fn classify_grpc_status(rest: &str, final_flush: bool) -> Option<bool> {
    for status in GRPC_STATUS_PREFIXES {
        if let Some(after) = rest.strip_prefix(status) {
            if after.starts_with(':') {
                return Some(true);
            }
            if let Some(code_rest) = after.strip_prefix(" (code ") {
                if code_rest
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_digit())
                {
                    return Some(true);
                }
                if !final_flush && code_rest.is_empty() {
                    return Some(false);
                }
                return None;
            }
            if let Some(paren_rest) = after.strip_prefix(" (") {
                if let Some(close) = paren_rest.find(')') {
                    let inside = &paren_rest[..close];
                    if !inside.is_empty() && inside.bytes().all(|b| b.is_ascii_digit()) {
                        return Some(true);
                    }
                    return None;
                }
                if !final_flush
                    && ("code ".starts_with(paren_rest)
                        || paren_rest.bytes().all(|b| b.is_ascii_digit()))
                {
                    return Some(false);
                }
                return None;
            }
            if !final_flush && (after.is_empty() || after == " ") {
                return Some(false);
            }
            return None;
        }
        if !final_flush && status.starts_with(rest) {
            return Some(false);
        }
    }
    None
}

fn classify_warning(text: &str, final_flush: bool) -> WarningMatch {
    let Some(stripped) = text.trim_start().strip_prefix('⚠') else {
        return WarningMatch::PlainText;
    };
    let message = stripped.trim_start_matches(['\u{fe0f}', ' ']);
    if message.is_empty() {
        return if final_flush || text.len() > MAX_PENDING_WARNING_BYTES {
            WarningMatch::PlainText
        } else {
            WarningMatch::Pending
        };
    }

    let mut pending = false;
    for prefix in STATIC_DIAGNOSTIC_PREFIXES {
        if message.starts_with(prefix) {
            return WarningMatch::Diagnostic(diagnostic_error(message));
        }
        if !final_flush && prefix.starts_with(message) {
            pending = true;
        }
    }
    match classify_grpc_status(message, final_flush) {
        Some(true) => return WarningMatch::Diagnostic(diagnostic_error(message)),
        Some(false) => pending = true,
        None => {}
    }
    match classify_http_status(message, final_flush) {
        Some(true) => return WarningMatch::Diagnostic(diagnostic_error(message)),
        Some(false) => pending = true,
        None => {}
    }

    if pending && !final_flush && text.len() <= MAX_PENDING_WARNING_BYTES {
        WarningMatch::Pending
    } else {
        WarningMatch::PlainText
    }
}

fn cli_warning(text: &str) -> Option<anyhow::Error> {
    match classify_warning(text, true) {
        WarningMatch::Diagnostic(err) => Some(err),
        WarningMatch::Pending | WarningMatch::PlainText => None,
    }
}

enum ModelSelection<'a> {
    Available(&'a Value),
    Unavailable,
    InvalidProtocol,
}

fn model_selection(config: &Value) -> ModelSelection<'_> {
    let Some(items) = config["configOptions"].as_array() else {
        return ModelSelection::InvalidProtocol;
    };
    let Some(selection) = items.iter().find(|item| item["id"] == "model") else {
        // Under offline or degraded networks, agy still returns ACP
        // `configOptions` (e.g. `mode`) while omitting `model` because it
        // could not fetch the remote catalog.
        return ModelSelection::Unavailable;
    };
    let Some(options) = selection["options"].as_array() else {
        return ModelSelection::InvalidProtocol;
    };
    if options.is_empty() {
        return ModelSelection::Unavailable;
    }
    ModelSelection::Available(selection)
}

fn option<'a>(config: &'a Value, name: &str) -> Option<&'a Value> {
    config["configOptions"]
        .as_array()?
        .iter()
        .find(|item| item["id"] == name)
}

fn available(config: &Value, key: &str, value: &str) -> bool {
    option(config, key)
        .and_then(|o| o["options"].as_array())
        .is_some_and(|values| values.iter().any(|entry| entry["value"] == value))
}

fn selected(config: &Value, key: &str, value: &str) -> bool {
    option(config, key).is_some_and(|item| item["currentValue"] == value)
}

fn check_binding(config: &Value, model: &ModelId) -> Result<()> {
    if config["configOptions"].is_array() && option(config, "model").is_none() {
        return Err(TransientFailure::connection(MODEL_CATALOG_UNAVAILABLE).into());
    }
    ensure!(
        selected(config, "model", &model.id),
        "Antigravity 会话的模型与选择不符，已停止任务"
    );
    ensure!(
        selected(config, "thought_level", model.effort.as_str()),
        "Antigravity 会话的思考强度与选择不符，已停止任务"
    );
    ensure!(selected(config, "mode", "default"), MODE);
    Ok(())
}

fn model_option(model: &Value, options: &Value) -> Option<ModelOption> {
    let thought = option(options, "thought_level")?;
    let levels: Vec<String> = thought["options"]
        .as_array()?
        .iter()
        .filter_map(|item| item["value"].as_str())
        .filter(|level| ReasoningEffort::new(*level).is_ok())
        .map(str::to_owned)
        .collect();
    if levels.is_empty() {
        return None;
    }
    let default = thought["currentValue"]
        .as_str()
        .filter(|v| levels.iter().any(|s| s == v));
    Some(ModelOption {
        id: model["value"].as_str()?.to_owned(),
        name: model["name"].as_str()?.to_owned(),
        capabilities: None,
        cost_hint: None,
        limits: None,
        reasoning_efforts: Some(levels),
        default_reasoning_effort: default.map(str::to_owned),
    })
}

fn permission(params: &Value, allow: bool) -> Value {
    let kind = if allow { "allow_once" } else { "reject_once" };
    let choice = params["options"]
        .as_array()
        .and_then(|options| options.iter().find(|item| item["kind"] == kind))
        .and_then(|item| item["optionId"].as_str());
    match choice {
        Some(id) => json!({"outcome":{"outcome":"selected","optionId":id}}),
        None => json!({"outcome":{"outcome":"cancelled"}}),
    }
}

fn check_error(frame: &Value, method: &str) -> Result<()> {
    if let Some(error) = frame.get("error") {
        match error["code"].as_i64() {
            Some(-32000) => bail!("Antigravity 需要 Google 登录，请重新连接"),
            Some(-32601) => bail!(PROTOCOL),
            Some(-32602) => match method {
                "session/set_config_option" => bail!("Antigravity 拒绝了配置请求，请刷新模型列表"),
                "session/prompt" => bail!("Antigravity 未接受本轮输入，请检查文字和附件"),
                _ => bail!("Antigravity 未接受会话参数，请检查 agy 版本"),
            },
            _ => {
                let code = error["code"].as_i64().unwrap_or_default();
                let diagnostic = error["message"].as_str().unwrap_or_default();
                if diagnostic.contains("RESOURCE_EXHAUSTED") || diagnostic.contains("429") {
                    return Err(TransientFailure::rate_limited(
                        "Antigravity 暂时限流，请在“模型与账号”查看可用额度和恢复时间",
                    )
                    .into());
                }
                if cli::looks_like_connection_error(diagnostic) {
                    return Err(TransientFailure::connection(format!(
                        "Antigravity 网络连接异常（ACP {code}），请检查网络连接"
                    ))
                    .into());
                }
                return Err(TransientFailure::upstream(format!(
                    "Antigravity 请求失败（ACP {code}），请检查登录、额度和网络"
                ))
                .into());
            }
        }
    }
    Ok(())
}

fn token_usage(usage: &Value) -> Option<TokenUsage> {
    // agy excludes cache hits from inputTokens and already counts thought
    // tokens in outputTokens. Polaris includes cached tokens in input_tokens.
    let count = |key: &str| usage[key].as_u64().map(|n| n.min(u32::MAX as u64) as u32);
    let cached_input_tokens = count("cachedReadTokens");
    Some(TokenUsage {
        input_tokens: count("inputTokens")?
            .saturating_add(cached_input_tokens.unwrap_or_default())
            .saturating_add(count("cachedWriteTokens").unwrap_or_default()),
        cached_input_tokens,
        output_tokens: count("outputTokens")?,
        embedding_tokens: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_never_widen_to_a_persistent_grant() {
        let params = json!({"options":[{"kind":"allow_always","optionId":"always"}]});
        for allowed in [true, false] {
            assert_eq!(
                permission(&params, allowed)["outcome"]["outcome"],
                "cancelled"
            );
        }
    }

    #[test]
    fn a_change_of_model_or_mode_invalidates_the_binding() {
        let mut config = json!({"configOptions":[
            {"id":"model","currentValue":"active"},
            {"id":"thought_level","currentValue":"deep"},
            {"id":"mode","currentValue":"default"}
        ]});
        let model = ModelId::new("active").with_effort(ReasoningEffort::new("deep").unwrap());
        check_binding(&config, &model).unwrap();
        for i in 0..3 {
            let previous = config["configOptions"][i]["currentValue"].take();
            config["configOptions"][i]["currentValue"] = json!("other");
            assert!(check_binding(&config, &model).is_err());
            config["configOptions"][i]["currentValue"] = previous;
        }
        let offline = json!({"configOptions":[{"id":"mode","currentValue":"default"}]});
        let err = check_binding(&offline, &model).unwrap_err();
        let transient = cli::transient_failure(&err).expect("missing model in configOptions is transient");
        assert_eq!(transient.kind, polaris_plugin_sdk::llm::TransientKind::Connection);
    }

    #[test]
    fn model_selection_distinguishes_offline_catalog_from_protocol_and_populated_list() {
        let offline_mode_only = json!({"configOptions":[
            {"id":"mode","currentValue":"default","options":[{"value":"default"}]}
        ]});
        assert!(matches!(
            model_selection(&offline_mode_only),
            ModelSelection::Unavailable
        ));

        let empty_models = json!({"configOptions":[
            {"id":"model","currentValue":"","options":[]},
            {"id":"mode","currentValue":"default","options":[{"value":"default"}]}
        ]});
        assert!(matches!(
            model_selection(&empty_models),
            ModelSelection::Unavailable
        ));

        let missing_config_options = json!({"sessionId":"abc"});
        assert!(matches!(
            model_selection(&missing_config_options),
            ModelSelection::InvalidProtocol
        ));

        let populated = json!({"configOptions":[
            {"id":"model","currentValue":"other","options":[{"value":"other"}]},
            {"id":"mode","currentValue":"default","options":[{"value":"default"}]}
        ]});
        assert!(matches!(
            model_selection(&populated),
            ModelSelection::Available(_)
        ));
    }

    #[test]
    fn cli_warning_and_acp_errors_classify_network_failures_as_connection() {
        use polaris_plugin_sdk::llm::TransientKind;

        let net_warn = cli_warning(
            "⚠ agent executor error: Post \"https://example.invalid\": dial tcp: lookup example.invalid: no such host (private-diagnostic)",
        )
        .unwrap();
        let transient = cli::transient_failure(&net_warn).unwrap();
        assert_eq!(transient.kind, TransientKind::Connection);
        assert!(!transient.message.contains("private-diagnostic"));

        let eof_warn = cli_warning("⚠ API error: Post \"https://example.invalid\": EOF").unwrap();
        assert_eq!(
            cli::transient_failure(&eof_warn).unwrap().kind,
            TransientKind::Connection
        );

        let acp_net_err = check_error(
            &json!({"error":{"code":-32001,"message":"proxyconnect tcp: connection refused (private-diagnostic)"}}),
            "session/prompt",
        )
        .unwrap_err();
        let transient = cli::transient_failure(&acp_net_err).unwrap();
        assert_eq!(transient.kind, TransientKind::Connection);
        assert!(!transient.message.contains("private-diagnostic"));
    }

    #[test]
    fn cli_warning_detects_grpc_and_http_status_warnings() {
        use polaris_plugin_sdk::llm::TransientKind;

        let bad_arg = cli_warning(
            "⚠ INVALID_ARGUMENT (code 400): Request contains an invalid argument (secret-payload)",
        )
        .expect("must classify INVALID_ARGUMENT as error");
        assert!(cli::transient_failure(&bad_arg).is_none());
        assert!(!bad_arg.to_string().contains("secret-payload"));

        let rate_limited =
            cli_warning("⚠ RESOURCE_EXHAUSTED (code 429): quota exceeded").unwrap();
        assert_eq!(
            cli::transient_failure(&rate_limited).unwrap().kind,
            TransientKind::Http(429)
        );

        let unauth = cli_warning("⚠ UNAUTHENTICATED (code 401): token expired").unwrap();
        assert!(cli::transient_failure(&unauth).is_none());

        let unavailable = cli_warning("⚠ UNAVAILABLE (code 503): backend unavailable").unwrap();
        assert_eq!(
            cli::transient_failure(&unavailable).unwrap().kind,
            TransientKind::Connection
        );

        let deadline = cli_warning("⚠ DEADLINE_EXCEEDED (code 504): upstream timeout").unwrap();
        assert_eq!(
            cli::transient_failure(&deadline).unwrap().kind,
            TransientKind::Timeout
        );

        let http_502 = cli_warning("⚠ HTTP 502 Bad Gateway").unwrap();
        assert_eq!(
            cli::transient_failure(&http_502).unwrap().kind,
            TransientKind::Connection
        );

        let http_400 = cli_warning("⚠ HTTP 400: malformed prompt").unwrap();
        assert!(cli::transient_failure(&http_400).is_none());

        // Ordinary prose starting with warning emoji must not be treated as a diagnostic.
        assert!(cli_warning("⚠ 注意：修改配置前请先备份").is_none());
        assert!(cli_warning("⚠ INTERNAL notes for reviewers").is_none());
        assert!(cli_warning("⚠ 400 元预算上限").is_none());
    }

    #[test]
    fn warning_buffer_streams_ordinary_text_and_catches_chunked_diagnostics() {
        // Immediate flush for ordinary warning-prefixed text.
        let mut buf = WarningBuffer::default();
        assert_eq!(
            buf.push("⚠ 注意：不要直接操作生产库").unwrap().as_deref(),
            Some("⚠ 注意：不要直接操作生产库")
        );
        assert_eq!(buf.flush().unwrap(), None);

        // Partial prefix diverges -> flushes immediately without dropping.
        let mut buf = WarningBuffer::default();
        assert_eq!(buf.push("⚠").unwrap(), None);
        assert_eq!(buf.push(" API").unwrap(), None);
        assert_eq!(
            buf.push(" 文档说明").unwrap().as_deref(),
            Some("⚠ API 文档说明")
        );

        // Pending ordinary text before tool_call or end_turn (even with no usage) is flushed, not dropped.
        let mut buf = WarningBuffer::default();
        assert_eq!(buf.push("⚠").unwrap(), None);
        assert_eq!(buf.flush().unwrap().as_deref(), Some("⚠"));
        assert_eq!(buf.flush().unwrap(), None);

        // Chunked gRPC diagnostic is caught as soon as prefix completes.
        let mut buf = WarningBuffer::default();
        assert_eq!(buf.push("⚠ ").unwrap(), None);
        assert_eq!(buf.push("INVALID_").unwrap(), None);
        assert_eq!(buf.push("ARGUMENT").unwrap(), None);
        assert!(buf.push(" (code 400): bad request").is_err());
    }

    #[test]
    fn finalize_session_dir_seals_only_when_closed_and_result_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = SessionDir::open_new(tmp.path(), "seal-test", "prof", "a@b.com").unwrap();
        dir.record_opened("sid-1").unwrap();
        let meta_path = dir.root_path().join("meta.json");
        let is_clean = || {
            let meta: crate::store::SessionMeta =
                serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
            meta.clean
        };

        // Abnormal exit (result_ok = false) must not seal.
        finalize_session_dir(Some(&dir), None, "sid-1", true, false).unwrap();
        assert!(!is_clean());

        // Close timeout (closed = false) must not seal.
        finalize_session_dir(Some(&dir), None, "sid-1", false, true).unwrap();
        assert!(!is_clean());

        // Only closed && result_ok seals clean = true.
        finalize_session_dir(Some(&dir), None, "sid-1", true, true).unwrap();
        assert!(is_clean());
    }

    #[test]
    fn dir_rollback_cleans_fork_dir_unless_disarmed() {
        let tmp = tempfile::tempdir().unwrap();
        let model = ModelId::new("native");
        let shared = crate::store::SharedProfile::new(model.clone()).unwrap();
        let base = shared.create("prof", "a@b.com").unwrap();
        shared.publish(base.seal("base-sid").unwrap()).unwrap();

        let (forked, _) = shared
            .fork(tmp.path(), "branch-1", "prof", "a@b.com", &model)
            .unwrap();
        let root = forked.root_path().to_owned();
        assert!(root.exists());
        {
            let _guard = DirRollback::arm(root.clone());
        }
        assert!(!root.exists(), "dropped rollback guard must remove failed fork dir");

        // Re-forking with the same key succeeds after rollback, and disarming keeps it.
        let (forked2, _) = shared
            .fork(tmp.path(), "branch-1", "prof", "a@b.com", &model)
            .unwrap();
        let root2 = forked2.root_path().to_owned();
        {
            let mut guard = DirRollback::arm(root2.clone());
            guard.disarm();
        }
        assert!(root2.exists(), "disarmed guard must preserve opened fork dir");
    }
}
