use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use polaris_protocol::{Frame, ServerEvent};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_async_with_config, WebSocketStream};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

type RootWs = WebSocketStream<TcpStream>;

const MAX_SERVERS: usize = 1024;
const MAX_PENDING: usize = 1024;
const MAX_WS_MESSAGE_BYTES: usize = 256 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SIGNAL_ACCEPT_TIMEOUT: Duration = Duration::from_secs(30);
const SIGNAL_RELAY_TTL: Duration = Duration::from_secs(60);

#[derive(Parser, Debug)]
#[command(name = "polaris-p2p", about = "Polaris WebRTC signaling rendezvous")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Public WSS rendezvous endpoint used to pair clients and servers.
    Rendezvous {
        /// Address to bind behind Caddy.
        #[arg(long, default_value = "127.0.0.1:7777")]
        bind: SocketAddr,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    RegisterServer {
        session: String,
        secret: String,
    },
    ServerRegistered {
        session: String,
    },
    #[serde(rename = "incoming_webrtc")]
    IncomingWebRtc {
        session: String,
        signal_id: String,
        sdp: String,
    },
    #[serde(rename = "accept_webrtc")]
    AcceptWebRtc {
        session: String,
        secret: String,
        signal_id: String,
    },
    #[serde(rename = "webrtc_offer")]
    WebRtcOffer {
        session: String,
        secret: String,
        sdp: String,
    },
    #[serde(rename = "webrtc_answer")]
    WebRtcAnswer {
        sdp: String,
    },
    #[serde(rename = "webrtc_candidate")]
    WebRtcCandidate {
        candidate: serde_json::Value,
    },
    #[serde(rename = "webrtc_complete")]
    WebRtcComplete {
        status: String,
    },
    Error {
        message: String,
    },
}

#[derive(Clone)]
struct ServerHandle {
    secret: String,
    tx: mpsc::Sender<Control>,
}

struct PendingSignal {
    session: String,
    ws: RootWs,
}

#[derive(Default)]
struct RendezvousState {
    servers: Mutex<HashMap<String, ServerHandle>>,
    pending: Mutex<HashMap<String, PendingSignal>>,
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();

    match Args::parse().command {
        Command::Rendezvous { bind } => run_rendezvous(bind).await,
    }
}

async fn run_rendezvous(bind: SocketAddr) -> Result<()> {
    let listener = TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding rendezvous on {bind}"))?;
    let local = listener.local_addr()?;
    println!("POLARIS_P2P_RENDEZVOUS ws://{local}/p2p");
    serve_rendezvous(listener).await
}

async fn serve_rendezvous(listener: TcpListener) -> Result<()> {
    let local = listener.local_addr()?;
    let state = Arc::new(RendezvousState::default());
    info!("polaris-p2p rendezvous listening for websocket upgrades on {local}");

    loop {
        let (stream, peer) = listener.accept().await?;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_rendezvous_conn(state, stream, peer).await {
                warn!("rendezvous connection {peer} failed: {e:#}");
            }
        });
    }
}

fn ws_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(MAX_WS_MESSAGE_BYTES),
        max_frame_size: Some(MAX_WS_MESSAGE_BYTES),
        ..Default::default()
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let max = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ba ^ bb);
    }
    diff == 0
}

fn session_tag(session: &str) -> &str {
    &session[..session.len().min(8)]
}

async fn handle_rendezvous_conn(
    state: Arc<RendezvousState>,
    stream: TcpStream,
    peer: SocketAddr,
) -> Result<()> {
    let mut ws = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        accept_async_with_config(stream, Some(ws_config())),
    )
    .await
    .context("websocket handshake timed out")?
    .with_context(|| format!("accepting websocket from {peer}"))?;
    let first_text = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_text_ws(&mut ws))
        .await
        .context("reading first websocket frame timed out")?
        .context("reading first websocket frame")?;

    let first: Control = match serde_json::from_str(&first_text) {
        Ok(first) => first,
        Err(e) => {
            warn!("rejecting non-control p2p websocket from {peer}: {e}");
            write_polaris_rejection(
                &mut ws,
                None,
                "p2p root accepts WebRTC signaling only; direct websocket relay is disabled",
            )
            .await
            .ok();
            return Ok(());
        }
    };

    match first {
        Control::RegisterServer { session, secret } => {
            if session.is_empty() || secret.is_empty() || session.len() > 128 || secret.len() > 256
            {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "invalid session or secret".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            }
            let (tx, mut rx) = mpsc::channel::<Control>(32);
            {
                let mut servers = state.servers.lock().await;
                if let Some(existing) = servers.get(&session) {
                    if !existing.tx.is_closed() && !constant_time_eq(&existing.secret, &secret) {
                        drop(servers);
                        write_control_ws(
                            &mut ws,
                            &Control::Error {
                                message: "session is already registered with a different secret"
                                    .into(),
                            },
                        )
                        .await
                        .ok();
                        return Ok(());
                    }
                } else if servers.len() >= MAX_SERVERS {
                    drop(servers);
                    write_control_ws(
                        &mut ws,
                        &Control::Error {
                            message: "rendezvous capacity reached".into(),
                        },
                    )
                    .await
                    .ok();
                    return Ok(());
                }
                servers.insert(
                    session.clone(),
                    ServerHandle {
                        secret,
                        tx: tx.clone(),
                    },
                );
            }
            write_control_ws(
                &mut ws,
                &Control::ServerRegistered {
                    session: session.clone(),
                },
            )
            .await?;
            info!(
                "server registered session={}.. from {peer}",
                session_tag(&session)
            );

            loop {
                tokio::select! {
                    Some(frame) = rx.recv() => {
                        if write_control_ws(&mut ws, &frame).await.is_err() {
                            break;
                        }
                    }
                    msg = ws.next() => {
                        match msg {
                            Some(Ok(Message::Close(_))) | None => break,
                            Some(Ok(_)) => {}
                            Some(Err(_)) => break,
                        }
                    }
                }
            }

            let mut servers = state.servers.lock().await;
            if servers
                .get(&session)
                .is_some_and(|handle| handle.tx.same_channel(&tx))
            {
                servers.remove(&session);
            }
            info!("server unregistered session={}..", session_tag(&session));
            Ok(())
        }
        Control::WebRtcOffer {
            session,
            secret,
            sdp,
        } => {
            let handle = {
                let servers = state.servers.lock().await;
                servers.get(&session).cloned()
            };
            let Some(handle) = handle else {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "server is not registered".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            };
            if !constant_time_eq(&handle.secret, &secret) {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "invalid p2p session secret".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            }

            let signal_id = Uuid::new_v4().to_string();
            {
                let mut pending = state.pending.lock().await;
                if pending.len() >= MAX_PENDING {
                    drop(pending);
                    write_control_ws(
                        &mut ws,
                        &Control::Error {
                            message: "too many pending signaling sessions".into(),
                        },
                    )
                    .await
                    .ok();
                    return Ok(());
                }
                pending.insert(
                    signal_id.clone(),
                    PendingSignal {
                        session: session.clone(),
                        ws,
                    },
                );
            }
            if handle
                .tx
                .try_send(Control::IncomingWebRtc {
                    session: session.clone(),
                    signal_id: signal_id.clone(),
                    sdp,
                })
                .is_err()
            {
                let pending = state.pending.lock().await.remove(&signal_id);
                if let Some(pending) = pending {
                    reject_pending_signal(pending.ws, "server disconnected or signaling queue full")
                        .await
                        .ok();
                }
                return Ok(());
            }

            let state2 = state.clone();
            tokio::spawn(async move {
                tokio::time::sleep(SIGNAL_ACCEPT_TIMEOUT).await;
                let stale = state2.pending.lock().await.remove(&signal_id);
                if let Some(pending) = stale {
                    warn!("webrtc signal {signal_id} timed out waiting for server accept");
                    reject_pending_signal(pending.ws, "server accept timed out")
                        .await
                        .ok();
                }
            });
            Ok(())
        }
        Control::AcceptWebRtc {
            session,
            secret,
            signal_id,
        } => {
            let valid = {
                let servers = state.servers.lock().await;
                servers
                    .get(&session)
                    .is_some_and(|handle| constant_time_eq(&handle.secret, &secret))
            };
            if !valid {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "invalid p2p session secret".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            }

            let client_ws = {
                let mut pending = state.pending.lock().await;
                let matches_session = pending
                    .get(&signal_id)
                    .is_some_and(|entry| entry.session == session);
                if matches_session {
                    pending.remove(&signal_id).map(|entry| entry.ws)
                } else {
                    None
                }
            };
            let Some(client_ws) = client_ws else {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "webrtc signal is not pending".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            };
            info!(
                "paired webrtc signaling {signal_id} for session={}..",
                session_tag(&session)
            );
            tokio::spawn(async move {
                match tokio::time::timeout(SIGNAL_RELAY_TTL, relay_websockets(client_ws, ws)).await
                {
                    Ok(Ok(())) => info!("webrtc signaling {signal_id} closed"),
                    Ok(Err(e)) => warn!("webrtc signaling {signal_id} failed: {e:#}"),
                    Err(_) => info!("webrtc signaling {signal_id} expired after ttl"),
                }
            });
            Ok(())
        }
        other => {
            write_control_ws(
                &mut ws,
                &Control::Error {
                    message: format!("unexpected initial frame: {other:?}"),
                },
            )
            .await
            .ok();
            Ok(())
        }
    }
}

async fn reject_pending_signal(mut ws: RootWs, message: &str) -> Result<()> {
    write_control_ws(
        &mut ws,
        &Control::Error {
            message: message.to_string(),
        },
    )
    .await
}

#[cfg(test)]
async fn read_control_ws<S>(ws: &mut WebSocketStream<S>) -> Result<Control>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(text) => {
                return serde_json::from_str(&text)
                    .with_context(|| format!("invalid control frame: {text}"));
            }
            Message::Close(_) => anyhow::bail!("websocket closed"),
            Message::Ping(_) | Message::Pong(_) => {}
            other => anyhow::bail!("expected control text frame, got {other:?}"),
        }
    }
    anyhow::bail!("websocket closed")
}

async fn read_text_ws<S>(ws: &mut WebSocketStream<S>) -> Result<String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(text) => return Ok(text.to_string()),
            Message::Close(_) => anyhow::bail!("websocket closed"),
            Message::Ping(_) | Message::Pong(_) => {}
            other => anyhow::bail!("expected text frame, got {other:?}"),
        }
    }
    anyhow::bail!("websocket closed")
}

async fn write_control_ws<S>(ws: &mut WebSocketStream<S>, frame: &Control) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ws.send(Message::Text(serde_json::to_string(frame)?))
        .await?;
    Ok(())
}

async fn write_polaris_rejection<S>(
    ws: &mut WebSocketStream<S>,
    correlation: Option<u64>,
    reason: &str,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let frame = Frame {
        seq: 0,
        correlation,
        payload: ServerEvent::HelloRejected {
            reason: reason.to_string(),
        },
    };
    ws.send(Message::Text(serde_json::to_string(&frame)?))
        .await?;
    Ok(())
}

async fn relay_websockets<L, R>(
    mut left: WebSocketStream<L>,
    mut right: WebSocketStream<R>,
) -> Result<()>
where
    L: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        tokio::select! {
            msg = left.next() => {
                let Some(msg) = msg else { break };
                if !forward_ws_message(msg?, &mut right).await? {
                    break;
                }
            }
            msg = right.next() => {
                let Some(msg) = msg else { break };
                if !forward_ws_message(msg?, &mut left).await? {
                    break;
                }
            }
        }
    }
    let _ = left.close(None).await;
    let _ = right.close(None).await;
    Ok(())
}

async fn forward_ws_message<S>(msg: Message, dst: &mut WebSocketStream<S>) -> Result<bool>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match msg {
        Message::Binary(bytes) => dst.send(Message::Binary(bytes)).await?,
        Message::Text(text) => dst.send(Message::Text(text)).await?,
        Message::Close(_) => return Ok(false),
        Message::Ping(bytes) => dst.send(Message::Ping(bytes)).await?,
        Message::Pong(bytes) => dst.send(Message::Pong(bytes)).await?,
        Message::Frame(_) => {}
    }
    Ok(true)
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::connect_async;

    #[tokio::test]
    async fn pairs_authenticated_webrtc_signaling() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("ws://{}/p2p", listener.local_addr()?);
            let rendezvous = tokio::spawn(serve_rendezvous(listener));
            let (mut server, _) = connect_async(&url).await?;
            write_control_ws(
                &mut server,
                &Control::RegisterServer {
                    session: "device".into(),
                    secret: "secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server).await?,
                Control::ServerRegistered { .. }
            ));

            // Another server with wrong secret cannot hijack an active session.
            let (mut hijacker, _) = connect_async(&url).await?;
            write_control_ws(
                &mut hijacker,
                &Control::RegisterServer {
                    session: "device".into(),
                    secret: "other-secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut hijacker).await?,
                Control::Error { .. }
            ));

            // Register a second legitimate session and verify it cannot steal device's pending signal.
            let (mut other_server, _) = connect_async(&url).await?;
            write_control_ws(
                &mut other_server,
                &Control::RegisterServer {
                    session: "other-device".into(),
                    secret: "other-secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut other_server).await?,
                Control::ServerRegistered { .. }
            ));

            let (mut rejected, _) = connect_async(&url).await?;
            write_control_ws(
                &mut rejected,
                &Control::WebRtcOffer {
                    session: "device".into(),
                    secret: "wrong".into(),
                    sdp: "offer".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut rejected).await?,
                Control::Error { .. }
            ));

            let (mut client, _) = connect_async(&url).await?;
            write_control_ws(
                &mut client,
                &Control::WebRtcOffer {
                    session: "device".into(),
                    secret: "secret".into(),
                    sdp: "offer".into(),
                },
            )
            .await?;
            let signal_id = match read_control_ws(&mut server).await? {
                Control::IncomingWebRtc {
                    session,
                    signal_id,
                    sdp,
                } => {
                    assert_eq!(session, "device");
                    assert_eq!(sdp, "offer");
                    signal_id
                }
                other => anyhow::bail!("unexpected offer: {other:?}"),
            };

            // Cross-session AcceptWebRtc must be rejected and leave victim's pending signal intact.
            let (mut thief, _) = connect_async(&url).await?;
            write_control_ws(
                &mut thief,
                &Control::AcceptWebRtc {
                    session: "other-device".into(),
                    secret: "other-secret".into(),
                    signal_id: signal_id.clone(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut thief).await?,
                Control::Error { .. }
            ));

            let (mut answer, _) = connect_async(&url).await?;
            write_control_ws(
                &mut answer,
                &Control::AcceptWebRtc {
                    session: "device".into(),
                    secret: "secret".into(),
                    signal_id,
                },
            )
            .await?;
            write_control_ws(
                &mut answer,
                &Control::WebRtcAnswer {
                    sdp: "answer".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut client).await?,
                Control::WebRtcAnswer { sdp } if sdp == "answer"
            ));
            let candidate = serde_json::json!({"candidate":"candidate:1", "sdpMid":"0"});
            write_control_ws(
                &mut client,
                &Control::WebRtcCandidate {
                    candidate: candidate.clone(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut answer).await?,
                Control::WebRtcCandidate { candidate: received } if received == candidate
            ));
            client.close(None).await?;
            answer.close(None).await?;
            server.close(None).await?;
            other_server.close(None).await?;
            rendezvous.abort();
            anyhow::Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn rejects_direct_polaris_websocket_relay() -> Result<()> {
        let rendezvous_listener = TcpListener::bind("127.0.0.1:0").await?;
        let rendezvous_addr = rendezvous_listener.local_addr()?;
        let rendezvous = tokio::spawn(serve_rendezvous(rendezvous_listener));
        let rendezvous_url = format!("ws://{rendezvous_addr}/p2p");

        let (mut client_ws, _) = connect_async(&rendezvous_url).await?;
        let hello = serde_json::json!({
            "seq": 7,
            "correlation": null,
            "payload": {
                "type": "hello",
                "token": "direct-token",
                "client_id": "00000000-0000-0000-0000-000000000001",
                "client_kind": "web",
                "protocol_version": polaris_protocol::PROTOCOL_VERSION,
            }
        });
        client_ws
            .send(Message::Text(serde_json::to_string(&hello)?))
            .await?;
        let Some(msg) = client_ws.next().await else {
            anyhow::bail!("missing rejection");
        };
        let Message::Text(text) = msg? else {
            anyhow::bail!("expected rejection text");
        };
        let frame: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(frame["payload"]["type"], "hello_rejected");
        assert!(frame["payload"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("signaling only"));

        rendezvous.abort();
        Ok(())
    }

    #[test]
    fn uses_webrtc_control_names() -> Result<()> {
        let offer = Control::WebRtcOffer {
            session: "session".into(),
            secret: "secret".into(),
            sdp: "v=0\r\n".into(),
        };
        assert_eq!(
            serde_json::to_value(&offer)?["type"],
            serde_json::Value::String("webrtc_offer".into())
        );

        let incoming: Control = serde_json::from_value(serde_json::json!({
            "type": "incoming_webrtc",
            "session": "session",
            "signal_id": "sig-1",
            "sdp": "v=0\r\n"
        }))?;
        assert!(matches!(incoming, Control::IncomingWebRtc { .. }));

        let accept = Control::AcceptWebRtc {
            session: "session".into(),
            secret: "secret".into(),
            signal_id: "sig-1".into(),
        };
        assert_eq!(
            serde_json::to_value(&accept)?["type"],
            serde_json::Value::String("accept_webrtc".into())
        );

        let answer = Control::WebRtcAnswer {
            sdp: "v=0\r\n".into(),
        };
        assert_eq!(
            serde_json::to_value(&answer)?["type"],
            serde_json::Value::String("webrtc_answer".into())
        );

        Ok(())
    }
}
