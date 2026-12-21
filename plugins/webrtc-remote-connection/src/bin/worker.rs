use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use polaris_p2p::transport::{normalize_rendezvous_url, run_server_registration_until};
use polaris_plugin_sdk::plugin_io::{self, PluginConfiguration, TransportHost};
use serde_json::json;
use tokio::sync::{mpsc, watch, Mutex};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{connect_async_with_config, tungstenite::Message};

const LOCAL_BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const BRIDGE_MAX_WS_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const REGISTRATION_STOP_TIMEOUT: Duration = Duration::from_secs(5);

struct ActiveRegistration {
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl ActiveRegistration {
    async fn stop(mut self, timeout: Duration) {
        let _ = self.shutdown.send(true);
        if tokio::time::timeout(timeout, &mut self.task).await.is_err() {
            self.task.abort();
            let _ = self.task.await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let registration = Arc::new(Mutex::new(None::<ActiveRegistration>));
    let serve_registration = registration.clone();
    let result = plugin_io::serve(move |method, data| {
        let registration = serve_registration.clone();
        async move {
            Ok(match method.as_str() {
                "describe" => json!([plugin_io::VERSION, "webrtc-remote-connection"]),
                "configure" => {
                    let config: PluginConfiguration = serde_json::from_value(data)?;
                    let TransportHost { host, token } =
                        config.transport.context("missing transport host")?;
                    let endpoint = config
                        .settings
                        .get("signal-endpoint")
                        .context("missing signal-endpoint setting")?;
                    let url = if endpoint.is_empty() {
                        None
                    } else {
                        let url = normalize_rendezvous_url(endpoint);
                        let request = url::Url::parse(&url).context("信令地址无效")?;
                        anyhow::ensure!(
                            matches!(request.scheme(), "ws" | "wss") && request.host().is_some(),
                            "信令地址必须使用 ws 或 wss"
                        );
                        Some(url)
                    };

                    let mut current = registration.lock().await;
                    if let Some(previous) = current.take() {
                        previous.stop(REGISTRATION_STOP_TIMEOUT).await;
                    }
                    if let Some(url) = url {
                        let (shutdown_tx, shutdown_rx) = watch::channel(false);
                        let task = tokio::spawn(run_server_registration_until(
                            url,
                            token,
                            Arc::new(move |incoming, outgoing| {
                                Box::pin(bridge(host.clone(), incoming, outgoing))
                            }),
                            shutdown_rx,
                        ));
                        *current = Some(ActiveRegistration {
                            shutdown: shutdown_tx,
                            task,
                        });
                    }
                    json!(null)
                }
                _ => anyhow::bail!("unknown transport operation"),
            })
        }
    })
    .await;

    if let Some(active) = registration.lock().await.take() {
        active.stop(REGISTRATION_STOP_TIMEOUT).await;
    }
    result
}

fn bridge_ws_config(max_message_bytes: usize) -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(max_message_bytes),
        max_frame_size: Some(max_message_bytes),
        ..Default::default()
    }
}

async fn bridge(
    url: String,
    incoming: mpsc::Receiver<String>,
    outgoing: mpsc::Sender<String>,
) {
    bridge_with_limits(
        url,
        incoming,
        outgoing,
        LOCAL_BRIDGE_CONNECT_TIMEOUT,
        BRIDGE_MAX_WS_MESSAGE_BYTES,
    )
    .await;
}

async fn bridge_with_limits(
    url: String,
    mut incoming: mpsc::Receiver<String>,
    outgoing: mpsc::Sender<String>,
    connect_timeout: Duration,
    max_message_bytes: usize,
) {
    let Ok(Ok((mut socket, _))) = tokio::time::timeout(
        connect_timeout,
        connect_async_with_config(url, Some(bridge_ws_config(max_message_bytes)), false),
    )
    .await
    else {
        return;
    };
    loop {
        tokio::select! {
            input = incoming.recv() => {
                let Some(input) = input else { break };
                if socket.send(Message::Text(input)).await.is_err() {
                    break;
                }
            }
            next = socket.next() => match next {
                Some(Ok(Message::Text(text))) => {
                    if outgoing.send(text).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            }
        }
    }
    let _ = socket.close(None).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    #[tokio::test]
    async fn bridge_connect_times_out_when_peer_stalls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _stalled = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        });

        let (_in_tx, in_rx) = mpsc::channel::<String>(1);
        let (out_tx, _out_rx) = mpsc::channel::<String>(1);

        let started = tokio::time::Instant::now();
        bridge_with_limits(
            format!("ws://{addr}/ws"),
            in_rx,
            out_tx,
            Duration::from_millis(120),
            BRIDGE_MAX_WS_MESSAGE_BYTES,
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn bridge_enforces_websocket_message_size_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.send(Message::Text("x".repeat(2048))).await;
            let _ = ws.next().await;
        });

        let (_in_tx, in_rx) = mpsc::channel::<String>(1);
        let (out_tx, mut out_rx) = mpsc::channel::<String>(1);

        bridge_with_limits(
            format!("ws://{addr}/ws"),
            in_rx,
            out_tx,
            Duration::from_secs(2),
            1024,
        )
        .await;

        assert!(out_rx.try_recv().is_err());
        let _ = server.await;
    }

    #[tokio::test]
    async fn active_registration_stop_signals_shutdown_and_awaits_task() {
        let (tx, mut rx) = watch::channel(false);
        let cleaned = Arc::new(tokio::sync::Notify::new());
        let cleaned_task = cleaned.clone();
        let task = tokio::spawn(async move {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
            cleaned_task.notify_one();
        });

        let active = ActiveRegistration { shutdown: tx, task };
        active.stop(Duration::from_secs(1)).await;
        tokio::time::timeout(Duration::from_millis(100), cleaned.notified())
            .await
            .expect("shutdown signal should trigger graceful task exit");
    }
}
