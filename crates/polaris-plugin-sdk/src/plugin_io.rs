//! JSON-lines transport shared by the host and native plugins.
use std::{
    collections::HashMap,
    future::Future,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
};

pub const VERSION: u32 = 2;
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
        let task = tokio::spawn(async move {
            let mut pending = HashMap::<u64, oneshot::Sender<_>>::new();
            loop {
                tokio::select! {
                    job = queue.recv() => {
                        let message = match job {
                            Some(Job::Request { message: message @ Message::Request { id, .. }, reply }) => {
                                pending.insert(id, reply);
                                message
                            }
                            Some(Job::Cancel(id)) => {
                                if pending.remove(&id).is_none() {
                                    continue;
                                }
                                Message::Cancel { id }
                            }
                            _ => break,
                        };
                        if write_line(&mut input, &message).await.is_err() {
                            break;
                        }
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
            let _ = child.kill().await;
        });
        Ok(Arc::new(Self {
            jobs,
            next: AtomicU64::new(1),
            task: task.abort_handle(),
        }))
    }

    pub fn is_alive(&self) -> bool {
        !self.jobs.is_closed()
    }

    pub fn stop(&self) {
        self.task.abort();
    }

    pub async fn call<T: DeserializeOwned>(&self, method: &str, data: impl Serialize) -> Result<T> {
        self.call_with_timeout(method, data, std::time::Duration::from_secs(360)).await
    }

    pub async fn call_with_timeout<T: DeserializeOwned>(&self, method: &str, data: impl Serialize, deadline: std::time::Duration) -> Result<T> {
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
        let response = tokio::time::timeout(deadline, answer).await.context("插件请求超时")?.context(DEAD)?;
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
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    let (completed, mut responses) = mpsc::unbounded_channel::<Response>();
    let mut running = HashMap::<u64, tokio::task::JoinHandle<()>>::new();

    let result = loop {
        tokio::select! {
            line = lines.next_line() => {
                let message = match line {
                    Ok(Some(line)) => match serde_json::from_str(&line) {
                        Ok(message) => message,
                        Err(error) => break Err(error.into()),
                    },
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error.into()),
                };
                match message {
                    Message::Request { id, method, data } => {
                        let reply = completed.clone();
                        let task = handle(method, data);
                        running.insert(id, tokio::spawn(async move {
                            let result = task.await.map_err(|error| error.to_string());
                            let _ = reply.send(Response { id, result });
                        }));
                    }
                    Message::Cancel { id } => {
                        if let Some(task) = running.remove(&id) {
                            task.abort();
                        }
                    }
                }
            }
            Some(response) = responses.recv() => {
                if running.remove(&response.id).is_some() {
                    if let Err(error) = write_line(&mut stdout, &response).await {
                        break Err(error);
                    }
                }
            }
        }
    };
    for task in running.into_values() {
        task.abort();
    }
    result
}

async fn write_line(writer: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}
