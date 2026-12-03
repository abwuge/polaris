use std::sync::Arc;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use polaris_p2p::transport::{normalize_rendezvous_url, run_server_registration};
use polaris_plugin_sdk::plugin_io::{self, PluginConfiguration, TransportHost};
use serde_json::json;
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[tokio::main]
async fn main() -> Result<()> {
    let registration = Arc::new(Mutex::new(None::<tokio::task::JoinHandle<()>>));
    plugin_io::serve(move |method, data| {
        let registration = registration.clone();
        async move {
            Ok(match method.as_str() {
                "describe" => json!([plugin_io::VERSION, "webrtc-remote-connection"]),
                "configure" => {
                    let config: PluginConfiguration = serde_json::from_value(data)?;
                    let TransportHost { host, token } = config.transport.context("missing transport host")?;
                    let endpoint = config.settings.get("signal-endpoint").context("missing signal-endpoint setting")?;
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
                        previous.abort();
                    }
                    if let Some(url) = url {
                        *current = Some(tokio::spawn(run_server_registration(
                            url,
                            token,
                            Arc::new(move |incoming, outgoing| {
                                Box::pin(bridge(host.clone(), incoming, outgoing))
                            }),
                        )));
                    }
                    json!(null)
                }
                _ => anyhow::bail!("unknown transport operation"),
            })
        }
    })
    .await
}

async fn bridge(
    url: String,
    mut incoming: mpsc::UnboundedReceiver<String>,
    outgoing: mpsc::UnboundedSender<String>,
) {
    let Ok((mut socket, _)) = connect_async(url).await else {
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
                    if outgoing.send(text).is_err() {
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
