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
    sync::{mpsc, oneshot, watch, Semaphore},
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
const MAX_IN_FLIGHT: usize = 64;

#[derive(Deserialize, Serialize)]
enum Message {
    Request {
        id: u64,
        method: String,
        data: Value,
    },
    Cancel {
        id: u64,
    },
}

#[derive(Deserialize, Serialize)]
struct Response {
    id: u64,
    result: Result<Value, String>,
}

enum Job {
    Request {
        message: Message,
        reply: oneshot::Sender<Result<Value, String>>,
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
            let mut pending = HashMap::<u64, oneshot::Sender<_>>::new();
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
                            if let Some(sender) = pending.remove(&reply.id) {
                                let _ = sender.send(reply.result);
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
        self.call_with_timeout(method, data, std::time::Duration::from_secs(360)).await
    }

    pub async fn call_with_timeout<T: DeserializeOwned>(&self, method: &str, data: impl Serialize, deadline: std::time::Duration) -> Result<T> {
        anyhow::ensure!(self.is_alive(), DEAD);
        let deadline = tokio::time::Instant::now() + deadline;
        let _permit = tokio::time::timeout_at(deadline, self.capacity.acquire())
            .await.context("插件请求排队超时")?.context(DEAD)?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        self.jobs
            .send(Job::Request {
                message: Message::Request {
                    id,
                    method: method.to_owned(),
                    data: serde_json::to_value(data)?,
                },
                reply,
            })
            .map_err(|_| anyhow::anyhow!(DEAD))?;
        let mut cancel = Cancel {
            worker: self,
            id,
            received: false,
        };
        let response = match tokio::time::timeout_at(deadline, answer).await.context("插件请求超时")? {
            Ok(response) => response,
            Err(error) => {
                self.alive.store(false, Ordering::Release);
                return Err(error).context(DEAD);
            }
        };
        cancel.received = true;
        Ok(serde_json::from_value(
            response.map_err(anyhow::Error::msg)?,
        )?)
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
                        Message::Request { id, method, data } => {
                            if running.contains_key(&id) {
                                break Err(anyhow::anyhow!("duplicate plugin request id"));
                            }
                            let reply = completed.clone();
                            let task = handle(method, data);
                            running.insert(id, tokio::spawn(async move {
                                let result = std::panic::AssertUnwindSafe(task).catch_unwind().await
                                    .map_err(|_| "插件请求处理程序异常终止".to_owned())
                                    .and_then(|r| r.map_err(|error| error.to_string()));
                                let _ = reply.send(Response { id, result });
                            }));
                        }
                        Message::Cancel { id } => {
                            if let Some(task) = running.remove(&id) { task.abort(); }
                        }
                    }
                }
                Some(response) = responses.recv() => {
                    if running.remove(&response.id).is_some() {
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
        write_line(&mut host_input, &Message::Request {id:1, method:"first".into(), data:Value::Null}).await.unwrap();
        // The first response cannot fit in the output pipe; the next large
        // request must nevertheless be consumed before we read that response.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            write_line(&mut host_input, &Message::Request {id:2, method:"cancel".into(), data:Value::String("b".repeat(2*1024*1024))}).await.unwrap();
            entered.notified().await;
            write_line(&mut host_input, &Message::Cancel {id:2}).await.unwrap();
            write_line(&mut host_input, &Message::Request {id:3, method:"echo".into(), data:Value::String("healthy".into())}).await.unwrap();
            let first: Response = serde_json::from_str(&host_output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(first.id,1);
            assert_eq!(first.result.unwrap().as_str().unwrap().len(),2*1024*1024);
            let last: Response = serde_json::from_str(&host_output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(last.id,3);
            assert_eq!(last.result.unwrap(),"healthy");
        }).await.expect("full duplex communication stalled");
        drop(host_input);
        plugin.await.unwrap().unwrap();
    }
}
