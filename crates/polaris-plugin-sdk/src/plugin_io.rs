//! JSON-lines transport shared by the host and native plugins.
use std::{
    collections::HashMap,
    future::Future,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
};

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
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
    pub settings: std::collections::BTreeMap<String, String>,
    pub transport: Option<TransportHost>,
}

const DEAD: &str = "插件进程已退出";
const FRAME_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(360);
const MAX_IN_FLIGHT: usize = 64;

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

enum Job {
    Request {
        message: Message,
        reply: mpsc::UnboundedSender<Payload>,
    },
    Cancel(u64),
}

pub struct Worker {
    jobs: mpsc::UnboundedSender<Job>,
    next: AtomicU64,
    task: tokio::task::AbortHandle,
    capacity: Semaphore,
    alive: Arc<AtomicBool>,
    closed: watch::Sender<bool>,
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
    pub fn start(executable: &Path, data_dir: &Path, credentials: &Path) -> Result<Arc<Self>> {
        std::fs::create_dir_all(data_dir)?;
        let mut child = Command::new(executable)
            .env_remove("POLARIS_HOME")
            .env("POLARIS_PLUGIN_DATA", data_dir)
            .env("POLARIS_CREDENTIALS_DIR", credentials)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .context("启动插件进程")?;
        let mut input = child.stdin.take().context("plugin stdin")?;
        let mut output = BufReader::new(child.stdout.take().context("plugin stdout")?).lines();
        let (jobs, mut queue) = mpsc::unbounded_channel();
        let alive = Arc::new(AtomicBool::new(true));
        let running = alive.clone();
        let (closed, _) = watch::channel(false);
        let closed_tx = closed.clone();
        let task = tokio::spawn(async move {
            // Reading and writing must be independently polled. Large requests
            // and responses can each exceed an OS pipe's capacity.
            let (outgoing, mut frames) = mpsc::unbounded_channel();
            let writer = async {
                while let Some(message) = frames.recv().await {
                    if write_line(&mut input, &message).await.is_err() {
                        break;
                    }
                }
            };
            // Keep pending replies outside the read future so their receivers
            // cannot observe a disconnect before the worker is marked dead.
            let mut pending = HashMap::<u64, mpsc::UnboundedSender<Payload>>::new();
            let reader = async {
                loop {
                    tokio::select! {
                        job = queue.recv() => {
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
                            if outgoing.send(message).is_err() { break; }
                        }
                        line = output.next_line() => {
                            let Ok(Some(line)) = line else { break };
                            let Ok(reply) = serde_json::from_str::<Response>(&line) else { break };
                            if let Some(sender) = pending.get(&reply.id) {
                                let done = matches!(reply.payload, Payload::Result(_));
                                let _ = sender.send(reply.payload);
                                if done { pending.remove(&reply.id); }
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
            let _ = child.kill().await;
        });
        Ok(Arc::new(Self {
            jobs,
            next: AtomicU64::new(1),
            task: task.abort_handle(),
            capacity: Semaphore::new(MAX_IN_FLIGHT),
            alive,
            closed,
        }))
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
        self.task.abort();
    }

    pub async fn call<T: DeserializeOwned>(&self, method: &str, data: impl Serialize) -> Result<T> {
        self.call_with_timeout(method, data, REQUEST_TIMEOUT).await
    }

    /// Provider transports enforce stream idle limits. A progressing completion
    /// may outlive a normal RPC, so only bound its admission to the worker.
    pub async fn complete<T: DeserializeOwned>(&self, data: impl Serialize) -> Result<T> {
        self.request(
            "complete",
            data,
            REQUEST_TIMEOUT,
            Some(ModelContext::capture()),
        )
        .await
    }

    pub async fn call_with_timeout<T: DeserializeOwned>(
        &self,
        method: &str,
        data: impl Serialize,
        deadline: std::time::Duration,
    ) -> Result<T> {
        self.request(method, data, deadline, None).await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        data: impl Serialize,
        deadline: std::time::Duration,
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
        let (reply, mut answer) = mpsc::unbounded_channel();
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
        loop {
            // Deliver events on the caller's task, in order, before returning
            // its final result. The worker reader has no per-request task locals.
            let payload = if streaming {
                answer.recv().await
            } else {
                tokio::time::timeout_at(deadline, answer.recv())
                    .await
                    .context("插件请求超时")?
            };
            match payload {
                Some(Payload::Event(event)) => {
                    anyhow::ensure!(streaming, "非模型请求收到了生成事件");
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
    mut stdout: impl AsyncWrite + Unpin,
    handle: F,
) -> Result<()>
where
    F: Fn(String, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    use futures_util::FutureExt;
    let mut lines = BufReader::new(input).lines();
    let (completed, mut responses) = mpsc::unbounded_channel::<Response>();
    let (outgoing, mut frames) = mpsc::unbounded_channel::<Response>();
    let mut running = HashMap::<u64, tokio::task::JoinHandle<()>>::new();

    let writer = async {
        while let Some(response) = frames.recv().await {
            write_line(&mut stdout, &response).await?;
        }
        Ok(())
    };
    let reader = async {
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
                                        let sink = Arc::new(move |event| {
                                            let _ = tx.send(Response { id, payload: Payload::Event(event) });
                                        });
                                        model.scope(sink, task).await
                                    } else {
                                        task.await
                                    }
                                };
                                let result = std::panic::AssertUnwindSafe(task).catch_unwind().await
                                    .map_err(|_| "插件请求处理程序异常终止".to_owned())
                                    .and_then(|r| r.map_err(|error| error.to_string()));
                                let _ = reply.send(Response { id, payload: Payload::Result(result) });
                            }));
                        }
                        Message::Cancel { id } => {
                            if let Some(task) = running.remove(&id) { task.abort(); }
                        }
                    }
                }
                Some(response) = responses.recv() => {
                    if running.contains_key(&response.id) {
                        if matches!(response.payload, Payload::Result(_)) {
                            running.remove(&response.id);
                        }
                        outgoing.send(response).map_err(|_| anyhow::anyhow!(DEAD))?;
                    }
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

async fn write_line(writer: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    // A non-reading worker must not remain "alive" with a permanently
    // blocked pipe. A partial frame is fatal, so close the whole connection.
    tokio::time::timeout(FRAME_WRITE_TIMEOUT, async {
        writer.write_all(&line).await?;
        writer.flush().await
    }).await.context("插件通信写入超时")??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
