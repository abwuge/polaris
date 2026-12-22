//! JSON-lines transport shared by the host and native plugins.
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{Context, Result};
use polaris_core::{PluginSetting, RuntimeTuning};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, watch, Semaphore},
};

use crate::llm::{
    stream_event, StreamEvent, StreamSink, HTTP_FALLBACK, SINGLE_ACCOUNTED_SEND, STREAM_SINK,
};

pub const VERSION: u32 = 3;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TransportHost {
    pub host: String,
    pub token: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfiguration {
    pub settings: BTreeMap<String, String>,
    pub transport: Option<TransportHost>,
}

impl PluginConfiguration {
    fn fields(manifest: &str) -> Result<Vec<PluginSetting>> {
        #[derive(Deserialize)]
        struct Manifest {
            settings: Vec<PluginSetting>,
        }
        Ok(serde_json::from_str::<Manifest>(manifest)?.settings)
    }

    pub fn defaults(manifest: &str) -> Result<BTreeMap<String, String>> {
        Ok(Self::fields(manifest)?.into_iter().map(|field| (field.id, field.default)).collect())
    }

    /// The transport stores strings. Numeric fields become integers only after
    /// checking the same range the host and editor read from the manifest.
    pub fn decode<T: DeserializeOwned>(manifest: &str, settings: &BTreeMap<String, String>) -> Result<T> {
        let fields = Self::fields(manifest)?;
        Ok(serde_json::from_value(Self::validated_values(&fields, settings)?)?)
    }

    pub fn validated_values(fields: &[PluginSetting], settings: &BTreeMap<String, String>) -> Result<Value> {
        anyhow::ensure!(fields.len() == settings.len(), "Plugin settings do not match manifest");
        let mut values = serde_json::Map::new();
        for field in fields {
            let id = &field.id;
            let raw = settings.get(id).with_context(|| format!("Missing plugin setting {id}"))?;
            anyhow::ensure!(raw.len() <= 4096, "Plugin setting {id} exceeds 4096 bytes");
            let value = if let Some([min, max]) = field.range {
                let n = raw.parse::<u32>().ok()
                    .filter(|number| !raw.starts_with('+') && (min..=max).contains(number))
                    .with_context(|| format!("{id} must be an integer in {min}–{max}"))?;
                Value::from(n)
            } else {
                Value::String(raw.clone())
            };
            anyhow::ensure!(values.insert(id.clone(), value).is_none(), "Duplicate plugin setting {id}");
        }
        Ok(Value::Object(values))
    }
}

const DEAD: &str = "插件进程已退出";
const POLICY: &str = "POLARIS_PLUGIN_POLICY";

/// Only the Responses detector needs these limits. They travel with the
/// transport so API clients and plugin clients evaluate the same stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepetitionPolicy {
    pub text: usize,
    pub arguments: usize,
    pub window: usize,
    pub stride: usize,
    pub copies: usize,
    pub fill: usize,
    pub tail: usize,
    pub symbols: usize,
}

impl From<RuntimeTuning> for RepetitionPolicy {
    fn from(tuning: RuntimeTuning) -> Self {
        Self {
            text: tuning.repeat_text_chars as usize,
            arguments: tuning.repeat_argument_chars as usize,
            window: tuning.repeat_window_chars as usize,
            stride: tuning.repeat_stride_chars as usize,
            copies: tuning.repeat_copies as usize,
            fill: tuning.repeat_fill_chars as usize,
            tail: tuning.repeat_tail_chars as usize,
            symbols: tuning.repeat_tail_symbols as usize,
        }
    }
}

impl Default for RepetitionPolicy {
    fn default() -> Self {
        RuntimeTuning::default().into()
    }
}

/// A worker and its descendants share one transport policy for their lifetime.
/// Only transport limits cross the process boundary, never application settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerPolicy {
    pub max_in_flight: u32,
    pub frame_write: Duration,
    pub request: Duration,
    pub setup: Duration,
    pub embedding: Duration,
    pub session_close: Duration,
    pub agent_usage: Duration,
    pub agent_poll: Duration,
    pub agent_close: Duration,
    pub model_connect: Duration,
    pub model_idle: Duration,
    pub repetition: RepetitionPolicy,
}

impl From<RuntimeTuning> for WorkerPolicy {
    fn from(tuning: RuntimeTuning) -> Self {
        let secs = |value: u32| Duration::from_secs(value.into());
        Self {
            max_in_flight: tuning.plugin_in_flight,
            frame_write: secs(tuning.plugin_frame_secs),
            request: secs(tuning.plugin_request_secs),
            setup: secs(tuning.plugin_setup_secs),
            embedding: secs(tuning.plugin_embedding_secs),
            session_close: secs(tuning.plugin_session_close_secs),
            agent_usage: secs(tuning.plugin_agent_usage_secs),
            agent_poll: secs(tuning.plugin_agent_poll_secs),
            agent_close: secs(tuning.plugin_agent_close_secs),
            model_connect: secs(tuning.model_connect_secs),
            model_idle: secs(tuning.model_idle_secs),
            repetition: tuning.into(),
        }
    }
}

impl Default for WorkerPolicy {
    fn default() -> Self {
        RuntimeTuning::default().into()
    }
}

impl WorkerPolicy {
    /// Standalone processes use the same defaults as a fresh installation.
    pub fn from_host() -> Result<Self> {
        match std::env::var(POLICY) {
            Ok(value) => serde_json::from_str(&value).context("invalid plugin transport policy"),
            Err(std::env::VarError::NotPresent) => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct ModelContext {
    single_send: bool,
    http_fallback: bool,
}

impl ModelContext {
    fn capture() -> Self {
        Self {
            single_send: SINGLE_ACCOUNTED_SEND.try_with(|_| ()).is_ok(),
            http_fallback: HTTP_FALLBACK.try_with(|_| ()).is_ok(),
        }
    }

    async fn scope<F: Future>(self, sink: StreamSink, task: F) -> F::Output {
        let task = STREAM_SINK.scope(sink, task);
        let call = async {
            if self.single_send {
                SINGLE_ACCOUNTED_SEND.scope((), task).await
            } else {
                task.await
            }
        };
        if self.http_fallback {
            HTTP_FALLBACK.scope((), call).await
        } else {
            call.await
        }
    }
}

#[derive(Deserialize, Serialize)]
enum Message {
    Request {
        id: u64,
        method: String,
        data: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<ModelContext>,
    },
    Cancel {
        id: u64,
    },
}

#[derive(Deserialize, Serialize)]
struct Response {
    id: u64,
    #[serde(flatten)]
    payload: Payload,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Payload {
    Event(StreamEvent),
    Result(Result<Value, String>),
}

/// Maximum JSON-line frame size accepted on host and plugin stdio pipes.
pub(crate) const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const STREAM_CHANNEL_CAPACITY: usize = 256;
const OUTGOING_CHANNEL_CAPACITY: usize = 64;

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if pid == 0 {
        return;
    }
    if let Ok(pgid) = i32::try_from(pid) {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        const SIGKILL: i32 = 9;
        // SAFETY: `pgid > 0`, targeting only the child's own process group
        // created via `Command::process_group(0)`.
        unsafe {
            let _ = kill(-pgid, SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

struct ProcessGroupGuard(Arc<AtomicU32>);

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        let pid = self.0.swap(0, Ordering::AcqRel);
        kill_process_group(pid);
    }
}

/// Cancellation-safe line reader enforcing a strict maximum byte limit per line.
struct BoundedLines<R> {
    reader: R,
    buf: Vec<u8>,
    max_bytes: usize,
}

impl<R: AsyncBufRead + Unpin> BoundedLines<R> {
    fn new(reader: R, max_bytes: usize) -> Self {
        Self {
            reader,
            buf: Vec::new(),
            max_bytes,
        }
    }

    async fn next_line(&mut self) -> Result<Option<String>> {
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                break;
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                if self.buf.len().saturating_add(pos) > self.max_bytes {
                    self.buf.clear();
                    self.reader.consume(pos + 1);
                    anyhow::bail!("插件通信单帧超出上限（>{} 字节）", self.max_bytes);
                }
                self.buf.extend_from_slice(&available[..pos]);
                self.reader.consume(pos + 1);
                break;
            }
            if self.buf.len().saturating_add(available.len()) > self.max_bytes {
                let len = available.len();
                self.buf.clear();
                self.reader.consume(len);
                anyhow::bail!("插件通信单帧超出上限（>{} 字节）", self.max_bytes);
            }
            self.buf.extend_from_slice(available);
            let len = available.len();
            self.reader.consume(len);
        }
        let mut raw = std::mem::take(&mut self.buf);
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
        let line = String::from_utf8(raw).context("插件通信帧不是有效 UTF-8")?;
        Ok(Some(line))
    }
}

enum Job {
    Request {
        message: Message,
        reply: mpsc::Sender<Payload>,
    },
    Cancel(u64),
}

pub struct Worker {
    policy: WorkerPolicy,
    jobs: mpsc::UnboundedSender<Job>,
    next: AtomicU64,
    task: tokio::task::AbortHandle,
    child_pid: Arc<AtomicU32>,
    capacity: Semaphore,
    alive: Arc<AtomicBool>,
    closed: watch::Sender<bool>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Cancel<'a> {
    worker: &'a Worker,
    id: u64,
    received: bool,
}
impl Drop for Cancel<'_> {
    fn drop(&mut self) {
        if !self.received {
            let _ = self.worker.jobs.send(Job::Cancel(self.id));
        }
    }
}

impl Worker {
    pub fn start(executable: &Path, data_dir: &Path, credentials: &Path, policy: WorkerPolicy) -> Result<Arc<Self>> {
        Self::start_with_args(executable, &[], data_dir, credentials, policy)
    }

    pub fn start_with_args(
        executable: &Path,
        args: &[&str],
        data_dir: &Path,
        credentials: &Path,
        policy: WorkerPolicy,
    ) -> Result<Arc<Self>> {
        anyhow::ensure!(policy.max_in_flight > 0, "worker concurrency must be positive");
        std::fs::create_dir_all(data_dir)?;
        let mut cmd = Command::new(executable);
        cmd.args(args)
            .env(POLICY, serde_json::to_string(&policy)?)
            .env_remove("POLARIS_HOME")
            .env("POLARIS_PLUGIN_DATA", data_dir)
            .env("POLARIS_CREDENTIALS_DIR", credentials)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().context("启动插件进程")?;
        let child_pid = Arc::new(AtomicU32::new(child.id().unwrap_or(0)));
        let task_pid = child_pid.clone();
        let mut input = child.stdin.take().context("plugin stdin")?;
        let mut output = BoundedLines::new(
            BufReader::new(child.stdout.take().context("plugin stdout")?),
            MAX_FRAME_BYTES,
        );
        let (jobs, mut queue) = mpsc::unbounded_channel();
        let alive = Arc::new(AtomicBool::new(true));
        let running = alive.clone();
        let (closed, _) = watch::channel(false);
        let closed_tx = closed.clone();
        let task = tokio::spawn(async move {
            let _pg_guard = ProcessGroupGuard(task_pid.clone());
            // Reading and writing must be independently polled. Large requests
            // and responses can each exceed an OS pipe's capacity.
            let (outgoing, mut frames) = mpsc::channel::<Message>(OUTGOING_CHANNEL_CAPACITY);
            let writer = async {
                while let Some(message) = frames.recv().await {
                    if write_frame(&mut input, &message, policy.frame_write).await.is_err() {
                        break;
                    }
                }
            };
            // Keep pending replies outside the read future so their receivers
            // cannot observe a disconnect before the worker is marked dead.
            let mut pending = HashMap::<u64, mpsc::Sender<Payload>>::new();
            let mut next_outgoing: Option<Message> = None;
            let reader = async {
                loop {
                    tokio::select! {
                        job = queue.recv(), if next_outgoing.is_none() => {
                            let message = match job {
                                Some(Job::Request { message: message @ Message::Request { id, .. }, reply }) => {
                                    if reply.is_closed() { continue; }
                                    pending.insert(id, reply);
                                    message
                                }
                                Some(Job::Cancel(id)) => {
                                    if pending.remove(&id).is_none() { continue; }
                                    Message::Cancel { id }
                                }
                                _ => break,
                            };
                            next_outgoing = Some(message);
                        }
                        permit = outgoing.reserve(), if next_outgoing.is_some() => {
                            let Ok(permit) = permit else { break };
                            permit.send(next_outgoing.take().unwrap());
                        }
                        line = output.next_line() => {
                            let Ok(Some(line)) = line else { break };
                            let Ok(reply) = serde_json::from_str::<Response>(&line) else { break };
                            if let Some(sender) = pending.get(&reply.id).cloned() {
                                let done = matches!(reply.payload, Payload::Result(_));
                                let send_res = match sender.try_send(reply.payload) {
                                    Ok(()) => Ok(()),
                                    Err(mpsc::error::TrySendError::Full(payload)) => {
                                        sender.send(payload).await.map_err(|_| ())
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => Err(()),
                                };
                                if done || send_res.is_err() {
                                    pending.remove(&reply.id);
                                }
                            }
                        }
                    }
                }
            };
            // If either half fails, drop both halves and every pending reply.
            tokio::select! {
                _ = writer => {},
                _ = reader => {},
            }
            running.store(false, Ordering::Release);
            closed_tx.send_replace(true);
            queue.close();
            drop(pending);
            drop(queue);
            let pid = task_pid.swap(0, Ordering::AcqRel);
            kill_process_group(pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
        });
        Ok(Arc::new(Self {
            jobs,
            next: AtomicU64::new(1),
            task: task.abort_handle(),
            child_pid,
            capacity: Semaphore::new(policy.max_in_flight as usize),
            policy,
            alive,
            closed,
        }))
    }

    pub fn policy(&self) -> &WorkerPolicy {
        &self.policy
    }

    pub fn closed(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.jobs.is_closed()
    }

    pub fn stop(&self) {
        self.alive.store(false, Ordering::Release);
        self.closed.send_replace(true);
        let pid = self.child_pid.swap(0, Ordering::AcqRel);
        kill_process_group(pid);
        self.task.abort();
    }

    fn streaming_idle_timeout(&self) -> Duration {
        self.policy
            .model_idle
            .saturating_add(self.policy.model_connect)
            .max(Duration::from_millis(50))
    }

    pub async fn call<T: DeserializeOwned>(&self, method: &str, data: impl Serialize) -> Result<T> {
        self.call_with_timeout(method, data, self.policy.request).await
    }

    /// Provider transports enforce stream idle limits. A progressing completion
    /// may outlive a normal RPC, so the host enforces a per-event idle watchdog
    /// while bounding admission to the worker.
    pub async fn complete<T: DeserializeOwned>(&self, data: impl Serialize) -> Result<T> {
        self.request(
            "complete",
            data,
            self.policy.request,
            Some(ModelContext::capture()),
        )
        .await
    }

    pub async fn call_with_timeout<T: DeserializeOwned>(
        &self,
        method: &str,
        data: impl Serialize,
        deadline: Duration,
    ) -> Result<T> {
        self.request(method, data, deadline, None).await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        data: impl Serialize,
        deadline: Duration,
        model: Option<ModelContext>,
    ) -> Result<T> {
        anyhow::ensure!(self.is_alive(), DEAD);
        let deadline = tokio::time::Instant::now() + deadline;
        let _permit = tokio::time::timeout_at(deadline, self.capacity.acquire())
            .await
            .context("插件请求排队超时")?
            .context(DEAD)?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let streaming = model.is_some();
        let (reply, mut answer) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        self.jobs
            .send(Job::Request {
                message: Message::Request {
                    id,
                    method: method.to_owned(),
                    data: serde_json::to_value(data)?,
                    model,
                },
                reply,
            })
            .map_err(|_| anyhow::anyhow!(DEAD))?;
        let mut cancel = Cancel {
            worker: self,
            id,
            received: false,
        };
        let stream_idle = self.streaming_idle_timeout();
        let mut stream_deadline = tokio::time::Instant::now() + stream_idle;
        loop {
            // Deliver events on the caller's task, in order, before returning
            // its final result. The worker reader has no per-request task locals.
            let payload = if streaming {
                tokio::time::timeout_at(stream_deadline, answer.recv())
                    .await
                    .context("插件流式生成空闲超时")?
            } else {
                tokio::time::timeout_at(deadline, answer.recv())
                    .await
                    .context("插件请求超时")?
            };
            match payload {
                Some(Payload::Event(event)) => {
                    anyhow::ensure!(streaming, "非模型请求收到了生成事件");
                    stream_deadline = tokio::time::Instant::now() + stream_idle;
                    stream_event(event);
                }
                Some(Payload::Result(result)) => {
                    cancel.received = true;
                    return Ok(serde_json::from_value(result.map_err(anyhow::Error::msg)?)?);
                }
                None => {
                    self.alive.store(false, Ordering::Release);
                    anyhow::bail!(DEAD);
                }
            }
        }
    }
}

pub async fn serve<F, Fut>(handle: F) -> Result<()>
where
    F: Fn(String, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    serve_io(tokio::io::stdin(), tokio::io::stdout(), handle).await
}

async fn serve_io<F, Fut>(
    input: impl AsyncRead + Unpin,
    stdout: impl AsyncWrite + Unpin,
    handle: F,
) -> Result<()>
where
    F: Fn(String, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    serve_io_with_limit(input, stdout, handle, MAX_FRAME_BYTES).await
}

async fn serve_io_with_limit<F, Fut>(
    input: impl AsyncRead + Unpin,
    mut stdout: impl AsyncWrite + Unpin,
    handle: F,
    max_frame_bytes: usize,
) -> Result<()>
where
    F: Fn(String, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    use futures_util::FutureExt;
    let frame_write = WorkerPolicy::from_host()?.frame_write;
    let mut lines = BoundedLines::new(BufReader::new(input), max_frame_bytes);
    let (completed, mut responses) = mpsc::channel::<Response>(STREAM_CHANNEL_CAPACITY);
    let (outgoing, mut frames) = mpsc::channel::<Response>(OUTGOING_CHANNEL_CAPACITY);
    let mut running = HashMap::<u64, tokio::task::JoinHandle<()>>::new();

    let writer = async {
        while let Some(response) = frames.recv().await {
            write_frame(&mut stdout, &response, frame_write).await?;
        }
        Ok(())
    };
    let reader = async {
        let mut next_response: Option<Response> = None;
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    let Some(line) = line? else { break Ok(()); };
                    match serde_json::from_str(&line)? {
                        Message::Request { id, method, data, model } => {
                            if running.contains_key(&id) {
                                break Err(anyhow::anyhow!("duplicate plugin request id"));
                            }
                            let reply = completed.clone();
                            let task = handle(method, data);
                            running.insert(id, tokio::spawn(async move {
                                let task = async {
                                    if let Some(model) = model {
                                        let tx = reply.clone();
                                        // Bounded backpressure on synchronous UI progress events
                                        // prevents runaway streams from exhausting memory.
                                        let sink = Arc::new(move |event| {
                                            let _ = tx.try_send(Response { id, payload: Payload::Event(event) });
                                        });
                                        model.scope(sink, task).await
                                    } else {
                                        task.await
                                    }
                                };
                                let result = std::panic::AssertUnwindSafe(task).catch_unwind().await
                                    .map_err(|_| "插件请求处理程序异常终止".to_owned())
                                    .and_then(|r| r.map_err(|error| error.to_string()));
                                let _ = reply.send(Response { id, payload: Payload::Result(result) }).await;
                            }));
                        }
                        Message::Cancel { id } => {
                            if let Some(task) = running.remove(&id) { task.abort(); }
                        }
                    }
                }
                Some(response) = responses.recv(), if next_response.is_none() => {
                    if running.contains_key(&response.id) {
                        if matches!(response.payload, Payload::Result(_)) {
                            running.remove(&response.id);
                        }
                        next_response = Some(response);
                    }
                }
                permit = outgoing.reserve(), if next_response.is_some() => {
                    let Ok(permit) = permit else {
                        break Err(anyhow::anyhow!(DEAD));
                    };
                    permit.send(next_response.take().unwrap());
                }
            }
        }
    };
    let result = tokio::select! {
        result = writer => result,
        result = reader => result,
    };
    for task in running.into_values() {
        task.abort();
    }
    result
}

async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
    timeout: Duration,
) -> Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    // A non-reading worker must not remain "alive" with a permanently
    // blocked pipe. A partial frame is fatal, so close the whole connection.
    tokio::time::timeout(timeout, async {
        writer.write_all(&line).await?;
        writer.flush().await
    }).await.context("插件通信写入超时")??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn write_line(writer: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
        write_frame(writer, value, WorkerPolicy::default().frame_write).await
    }

    #[test]
    fn settings_decode_checks_numeric_ranges_without_coercing_text() {
        const MANIFEST: &str = r#"{"settings":[
            {"id":"threads","label":"Threads","placeholder":"","default":"2","range":[1,8]},
            {"id":"path","label":"Path","placeholder":"","default":"007"}
        ]}"#;
        let mut settings = PluginConfiguration::defaults(MANIFEST).unwrap();
        let values: Value = PluginConfiguration::decode(MANIFEST, &settings).unwrap();
        assert_eq!(values, serde_json::json!({"threads":2,"path":"007"}));
        for n in ["1", "8"] {
            settings.insert("threads".into(), n.into());
            assert!(PluginConfiguration::decode::<Value>(MANIFEST, &settings).is_ok());
        }
        for n in ["", "-1", "+1", " 2", "2 ", "1.5", "1e0", "0", "9", "4294967296"] {
            settings.insert("threads".into(), n.into());
            assert!(PluginConfiguration::decode::<Value>(MANIFEST, &settings).is_err());
        }
        settings.remove("threads");
        assert!(PluginConfiguration::decode::<Value>(MANIFEST, &settings).is_err());
        settings.insert("threads".into(), "2".into());
        settings.insert("undeclared".into(), "secret".into());
        assert!(PluginConfiguration::decode::<Value>(MANIFEST, &settings).is_err());
    }

    #[tokio::test]
    async fn model_scopes_end_on_cancellation_and_do_not_reach_ordinary_requests() {
        let (mut input, plugin_input) = tokio::io::duplex(4096);
        let (plugin_output, output) = tokio::io::duplex(4096);
        let mut output = BufReader::new(output).lines();
        struct OnDrop(Arc<tokio::sync::Notify>);
        impl Drop for OnDrop {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }
        let cancelled = Arc::new(tokio::sync::Notify::new());
        let notify = cancelled.clone();
        let plugin = tokio::spawn(serve_io(
            plugin_input,
            plugin_output,
            move |method, data| {
                let notify = notify.clone();
                async move {
                    if method == "complete" {
                        let _guard = OnDrop(notify);
                        assert!(SINGLE_ACCOUNTED_SEND.try_with(|_| ()).is_ok());
                        assert!(HTTP_FALLBACK.try_with(|_| ()).is_ok());
                        stream_event(StreamEvent::Reasoning);
                        stream_event(StreamEvent::ToolStarted("read".into()));
                        std::future::pending().await
                    } else {
                        assert!(SINGLE_ACCOUNTED_SEND.try_with(|_| ()).is_err());
                        assert!(HTTP_FALLBACK.try_with(|_| ()).is_err());
                        assert!(STREAM_SINK.try_with(|_| ()).is_err());
                        Ok(data)
                    }
                }
            },
        ));
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            write_line(
                &mut input,
                &Message::Request {
                    id: 1,
                    method: "complete".into(),
                    data: Value::Null,
                    model: Some(ModelContext {
                        single_send: true,
                        http_fallback: true,
                    }),
                },
            )
            .await
            .unwrap();
            for expected in [
                serde_json::json!("Reasoning"),
                serde_json::json!({"ToolStarted":"read"}),
            ] {
                let frame: Value =
                    serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(frame, serde_json::json!({ "id": 1, "event": expected }));
            }
            write_line(&mut input, &Message::Cancel { id: 1 })
                .await
                .unwrap();
            cancelled.notified().await;
            write_line(
                &mut input,
                &Message::Request {
                    id: 2,
                    method: "echo".into(),
                    data: Value::Bool(true),
                    model: None,
                },
            )
            .await
            .unwrap();
            let response: Response =
                serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(response.id, 2);
            assert!(matches!(
                response.payload,
                Payload::Result(Ok(Value::Bool(true)))
            ));
        })
        .await
        .expect("model request interfered with worker RPCs");
        drop(input);
        plugin.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn plugin_reads_and_cancels_while_large_response_is_blocked() {
        let (host_input, plugin_input) = tokio::io::duplex(4096);
        let (plugin_output, host_output) = tokio::io::duplex(4096);
        let mut host_input = host_input;
        let mut host_output = BufReader::new(host_output).lines();
        let entered = Arc::new(tokio::sync::Notify::new());
        let started = entered.clone();
        let plugin = tokio::spawn(serve_io(plugin_input, plugin_output, move |method, data| {
            let started = started.clone();
            async move {
                if method == "first" {
                    Ok(Value::String("a".repeat(2*1024*1024)))
                } else if method == "cancel" {
                    started.notify_one();
                    std::future::pending().await
                } else {
                    Ok(data)
                }
            }
        }));
        write_line(&mut host_input, &Message::Request {id:1, method:"first".into(), data:Value::Null, model: None}).await.unwrap();
        // The first response cannot fit in the output pipe; the next large
        // request must nevertheless be consumed before we read that response.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            write_line(&mut host_input, &Message::Request {id:2, method:"cancel".into(), data:Value::String("b".repeat(2*1024*1024)), model: None}).await.unwrap();
            entered.notified().await;
            write_line(&mut host_input, &Message::Cancel {id:2}).await.unwrap();
            write_line(&mut host_input, &Message::Request {id:3, method:"echo".into(), data:Value::String("healthy".into()), model: None}).await.unwrap();
            let first: Response = serde_json::from_str(&host_output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(first.id,1);
            let Payload::Result(Ok(value)) = first.payload else { panic!("expected success") };
            assert_eq!(value.as_str().unwrap().len(),2*1024*1024);
            let last: Response = serde_json::from_str(&host_output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(last.id,3);
            assert!(matches!(last.payload, Payload::Result(Ok(value)) if value == "healthy"));
        }).await.expect("full duplex communication stalled");
        drop(host_input);
        plugin.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn bounded_lines_enforces_limit_across_chunks_and_serve_io_rejects_oversized_frame() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut lines = BoundedLines::new(BufReader::new(reader), 16);
        writer.write_all(b"hello\r\n").await.unwrap();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("hello"));
        writer.write_all(b"0123456789abcdefX").await.unwrap();
        let err = lines.next_line().await.unwrap_err();
        assert!(err.to_string().contains("超出上限"), "{err}");

        // Plugin side `serve_io_with_limit` also rejects an oversized request line.
        let (mut host_in, plugin_in) = tokio::io::duplex(256);
        let (plugin_out, _host_out) = tokio::io::duplex(256);
        let plugin = tokio::spawn(serve_io_with_limit(
            plugin_in,
            plugin_out,
            |_m, d| async move { Ok(d) },
            32,
        ));
        host_in.write_all(&[b'x'; 64]).await.unwrap();
        let err = plugin.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("超出上限"), "{err}");
    }

    #[tokio::test]
    async fn bounded_stream_channel_handles_event_burst_and_delivers_final_result() {
        let (mut host_in, plugin_in) = tokio::io::duplex(4096);
        let (plugin_out, host_out) = tokio::io::duplex(4096);
        let mut host_out = BoundedLines::new(BufReader::new(host_out), MAX_FRAME_BYTES);
        let plugin = tokio::spawn(serve_io(plugin_in, plugin_out, |_m, _d| async move {
            // Burst more events than STREAM_CHANNEL_CAPACITY without deadlocking or OOMing.
            for _ in 0..(STREAM_CHANNEL_CAPACITY * 4) {
                stream_event(StreamEvent::Reasoning);
            }
            Ok(Value::String("done".into()))
        }));
        write_line(
            &mut host_in,
            &Message::Request {
                id: 1,
                method: "complete".into(),
                data: Value::Null,
                model: Some(ModelContext {
                    single_send: false,
                    http_fallback: false,
                }),
            },
        )
        .await
        .unwrap();
        let mut got_result = false;
        while let Some(line) = host_out.next_line().await.unwrap() {
            let resp: Response = serde_json::from_str(&line).unwrap();
            if let Payload::Result(Ok(val)) = resp.payload {
                assert_eq!(val, Value::String("done".into()));
                got_result = true;
                break;
            }
        }
        assert!(got_result);
        drop(host_in);
        plugin.await.unwrap().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worker_drop_kills_entire_process_group_including_grandchildren() {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!(
            "sleep 60 & echo $! > '{}'; wait",
            pid_file.display()
        );
        let worker = Worker::start_with_args(
            Path::new("/bin/sh"),
            &["-c", &script],
            &dir.path().join("data"),
            &dir.path().join("creds"),
            WorkerPolicy::default(),
        )
        .unwrap();

        // Wait for grandchild PID to be written.
        let mut grandchild_pid = None;
        for _ in 0..50 {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = text.trim().parse::<i32>() {
                    grandchild_pid = Some(pid);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let grandchild_pid = grandchild_pid.expect("grandchild process should have started");
        assert_eq!(unsafe { kill(grandchild_pid, 0) }, 0);

        // Dropping Worker must automatically stop and kill the entire process group.
        drop(worker);

        let mut exited = false;
        for _ in 0..50 {
            if unsafe { kill(grandchild_pid, 0) } != 0 {
                exited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(exited, "grandchild pid {grandchild_pid} survived Worker drop");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worker_streaming_idle_watchdog_resets_on_events_and_releases_semaphore() {
        let dir = tempfile::tempdir().unwrap();
        // A tiny shell worker:
        // - Request 1 ("complete"): emits two Reasoning events 200ms apart,
        //   then hangs silently until cancelled/next line.
        // - Request 2 ("ping"): immediately returns {"id":<id>,"result":{"Ok":"pong"}}.
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"complete"'*)
      sleep 0.2
      printf '{"id":2,"event":"Reasoning"}\n'
      sleep 0.2
      printf '{"id":2,"event":"Reasoning"}\n'
      ;;
    *'"method":"ping"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"id":%s,"result":{"Ok":"pong"}}\n' "$id"
      ;;
  esac
done
"#;
        let policy = WorkerPolicy {
            max_in_flight: 1,
            request: Duration::from_secs(5),
            model_connect: Duration::from_millis(150),
            model_idle: Duration::from_millis(350), // total watchdog = 500ms
            ..WorkerPolicy::default()
        };

        let worker = Worker::start_with_args(
            Path::new("/bin/sh"),
            &["-c", script],
            &dir.path().join("data"),
            &dir.path().join("creds"),
            policy,
        )
        .unwrap();

        // Warm up the shell process so spawn overhead does not eat into the watchdog window.
        let ready: String = worker.call("ping", Value::Null).await.unwrap();
        assert_eq!(ready, "pong");

        let started = tokio::time::Instant::now();
        let err = worker.complete::<Value>(Value::Null).await.unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            err.to_string().contains("空闲超时"),
            "expected streaming idle watchdog error, got: {err}"
        );
        // Must have survived past the first 500ms because events at ~200ms & ~400ms reset the watchdog.
        assert!(
            elapsed >= Duration::from_millis(650),
            "watchdog should reset on each event (elapsed: {elapsed:?})"
        );
        // Semaphore permit (max_in_flight=1) must be released so a subsequent RPC succeeds.
        let pong: String = worker.call("ping", Value::Null).await.unwrap();
        assert_eq!(pong, "pong");
        worker.stop();
    }
}
