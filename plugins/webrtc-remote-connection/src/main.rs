use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use polaris_protocol::{Frame, ServerEvent};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex, OwnedSemaphorePermit, Semaphore};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_async_with_config, WebSocketStream};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

type RootWs = WebSocketStream<TcpStream>;

const MAX_CONCURRENT_CONNECTIONS: usize = 2048;
const MAX_SERVERS: usize = 1024;
const MAX_PENDING: usize = 1024;
const MAX_PENDING_PER_SESSION: usize = 16;
const MAX_WS_MESSAGE_BYTES: usize = 256 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SIGNAL_ACCEPT_TIMEOUT: Duration = Duration::from_secs(30);
const SIGNAL_RELAY_TTL: Duration = Duration::from_secs(60);
const SERVER_PING_INTERVAL: Duration = Duration::from_secs(30);
const SERVER_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_RELAY_FRAMES: usize = 256;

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

#[derive(Clone, Debug)]
struct RendezvousConfig {
    max_concurrent_connections: usize,
    max_servers: usize,
    max_pending: usize,
    max_pending_per_session: usize,
    handshake_timeout: Duration,
    signal_accept_timeout: Duration,
    signal_relay_ttl: Duration,
    server_ping_interval: Duration,
    server_idle_timeout: Duration,
    max_relay_frames: usize,
}

impl Default for RendezvousConfig {
    fn default() -> Self {
        Self {
            max_concurrent_connections: MAX_CONCURRENT_CONNECTIONS,
            max_servers: MAX_SERVERS,
            max_pending: MAX_PENDING,
            max_pending_per_session: MAX_PENDING_PER_SESSION,
            handshake_timeout: HANDSHAKE_TIMEOUT,
            signal_accept_timeout: SIGNAL_ACCEPT_TIMEOUT,
            signal_relay_ttl: SIGNAL_RELAY_TTL,
            server_ping_interval: SERVER_PING_INTERVAL,
            server_idle_timeout: SERVER_IDLE_TIMEOUT,
            max_relay_frames: MAX_RELAY_FRAMES,
        }
    }
}

#[derive(Clone)]
struct ServerHandle {
    conn_id: u64,
    secret: String,
    tx: mpsc::Sender<Control>,
}

struct PendingSignal {
    session: String,
    ws: RootWs,
    _permit: OwnedSemaphorePermit,
}

struct RendezvousState {
    config: RendezvousConfig,
    conn_semaphore: Arc<Semaphore>,
    next_conn_id: AtomicU64,
    servers: Mutex<HashMap<String, ServerHandle>>,
    pending: Mutex<HashMap<String, PendingSignal>>,
}

impl RendezvousState {
    fn new(config: RendezvousConfig) -> Self {
        let conn_semaphore = Arc::new(Semaphore::new(config.max_concurrent_connections));
        Self {
            config,
            conn_semaphore,
            next_conn_id: AtomicU64::new(1),
            servers: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
        }
    }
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
    serve_rendezvous_with_config(listener, RendezvousConfig::default()).await
}

async fn serve_rendezvous_with_config(
    listener: TcpListener,
    config: RendezvousConfig,
) -> Result<()> {
    let local = listener.local_addr()?;
    let state = Arc::new(RendezvousState::new(config));
    info!("polaris-p2p rendezvous listening for websocket upgrades on {local}");

    loop {
        let (stream, peer) = listener.accept().await?;
        let Ok(permit) = state.conn_semaphore.clone().try_acquire_owned() else {
            warn!("rendezvous connection limit reached; rejecting {peer}");
            drop(stream);
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_rendezvous_conn(state, stream, peer, permit).await {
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
    permit: OwnedSemaphorePermit,
) -> Result<()> {
    let mut ws = tokio::time::timeout(
        state.config.handshake_timeout,
        accept_async_with_config(stream, Some(ws_config())),
    )
    .await
    .context("websocket handshake timed out")?
    .with_context(|| format!("accepting websocket from {peer}"))?;
    let first_text = tokio::time::timeout(state.config.handshake_timeout, read_text_ws(&mut ws))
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
            let _permit = permit;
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
            let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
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
                } else if servers.len() >= state.config.max_servers {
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
                        conn_id,
                        secret,
                        tx,
                    },
                );
            }
            if let Err(err) = write_control_ws(
                &mut ws,
                &Control::ServerRegistered {
                    session: session.clone(),
                },
            )
            .await
            {
                let mut servers = state.servers.lock().await;
                if servers
                    .get(&session)
                    .is_some_and(|handle| handle.conn_id == conn_id)
                {
                    servers.remove(&session);
                }
                return Err(err);
            }
            info!(
                "server registered session={}.. conn_id={conn_id} from {peer}",
                session_tag(&session)
            );

            let mut last_activity = tokio::time::Instant::now();
            let mut ping_interval = tokio::time::interval_at(
                last_activity + state.config.server_ping_interval,
                state.config.server_ping_interval,
            );
            ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let idle_sleep =
                tokio::time::sleep_until(last_activity + state.config.server_idle_timeout);
            tokio::pin!(idle_sleep);

            loop {
                tokio::select! {
                    maybe_frame = rx.recv() => {
                        let Some(frame) = maybe_frame else {
                            let _ = ws.close(None).await;
                            break;
                        };
                        if write_control_ws(&mut ws, &frame).await.is_err() {
                            break;
                        }
                    }
                    _ = ping_interval.tick() => {
                        if last_activity.elapsed() >= state.config.server_idle_timeout {
                            warn!(
                                "server control connection idle timeout session={}.. conn_id={conn_id}",
                                session_tag(&session)
                            );
                            let _ = ws.close(None).await;
                            break;
                        }
                        if ws.send(Message::Ping(Vec::new())).await.is_err() {
                            break;
                        }
                    }
                    _ = &mut idle_sleep => {
                        warn!(
                            "server control connection timed out waiting for activity session={}.. conn_id={conn_id}",
                            session_tag(&session)
                        );
                        let _ = ws.close(None).await;
                        break;
                    }
                    msg = ws.next() => {
                        match msg {
                            Some(Ok(Message::Close(_))) | None => break,
                            Some(Ok(Message::Ping(_))) => {
                                last_activity = tokio::time::Instant::now();
                                idle_sleep
                                    .as_mut()
                                    .reset(last_activity + state.config.server_idle_timeout);
                                if ws.flush().await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Pong(_)))
                            | Some(Ok(Message::Text(_)))
                            | Some(Ok(Message::Binary(_))) => {
                                last_activity = tokio::time::Instant::now();
                                idle_sleep
                                    .as_mut()
                                    .reset(last_activity + state.config.server_idle_timeout);
                            }
                            Some(Ok(Message::Frame(_))) => {}
                            Some(Err(_)) => break,
                        }
                    }
                }
            }

            let mut servers = state.servers.lock().await;
            if servers
                .get(&session)
                .is_some_and(|handle| handle.conn_id == conn_id)
            {
                servers.remove(&session);
            }
            info!(
                "server unregistered session={}.. conn_id={conn_id}",
                session_tag(&session)
            );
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
            if sdp.trim().is_empty() {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "empty webrtc offer sdp".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            }

            let signal_id = Uuid::new_v4().to_string();
            {
                let mut pending = state.pending.lock().await;
                if pending.len() >= state.config.max_pending {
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
                let session_pending = pending
                    .values()
                    .filter(|entry| entry.session == session)
                    .count();
                if session_pending >= state.config.max_pending_per_session {
                    drop(pending);
                    write_control_ws(
                        &mut ws,
                        &Control::Error {
                            message: "too many pending signaling sessions for this device".into(),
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
                        _permit: permit,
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
            let accept_timeout = state.config.signal_accept_timeout;
            tokio::spawn(async move {
                tokio::time::sleep(accept_timeout).await;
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

            let pending_signal = {
                let mut pending = state.pending.lock().await;
                let matches_session = pending
                    .get(&signal_id)
                    .is_some_and(|entry| entry.session == session);
                if matches_session {
                    pending.remove(&signal_id)
                } else {
                    None
                }
            };
            let Some(PendingSignal {
                ws: client_ws,
                _permit: client_permit,
                ..
            }) = pending_signal
            else {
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
            let relay_ttl = state.config.signal_relay_ttl;
            let max_relay_frames = state.config.max_relay_frames;
            tokio::spawn(async move {
                let _permits = (client_permit, permit);
                match tokio::time::timeout(
                    relay_ttl,
                    relay_websockets(client_ws, ws, max_relay_frames),
                )
                .await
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

fn is_allowed_relay_control(frame: &Control) -> bool {
    matches!(
        frame,
        Control::WebRtcAnswer { .. }
            | Control::WebRtcCandidate { .. }
            | Control::WebRtcComplete { .. }
            | Control::Error { .. }
    )
}

enum RelayDecision {
    Continue,
    Close,
    Reject(&'static str),
}

async fn relay_websockets<L, R>(
    mut left: WebSocketStream<L>,
    mut right: WebSocketStream<R>,
    max_frames: usize,
) -> Result<()>
where
    L: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + AsyncWrite + Unpin,
{
    let mut relayed_frames = 0usize;
    let mut rejection: Option<&'static str> = None;

    loop {
        let decision = tokio::select! {
            msg = left.next() => {
                let Some(msg) = msg else { break };
                forward_ws_message(msg?, &mut left, &mut right, &mut relayed_frames, max_frames).await?
            }
            msg = right.next() => {
                let Some(msg) = msg else { break };
                forward_ws_message(msg?, &mut right, &mut left, &mut relayed_frames, max_frames).await?
            }
        };
        match decision {
            RelayDecision::Continue => {}
            RelayDecision::Close => break,
            RelayDecision::Reject(reason) => {
                rejection = Some(reason);
                break;
            }
        }
    }

    let _ = left.close(None).await;
    let _ = right.close(None).await;
    if let Some(reason) = rejection {
        anyhow::bail!("{reason}");
    }
    Ok(())
}

async fn forward_ws_message<S, D>(
    msg: Message,
    src: &mut WebSocketStream<S>,
    dst: &mut WebSocketStream<D>,
    relayed_frames: &mut usize,
    max_frames: usize,
) -> Result<RelayDecision>
where
    S: AsyncRead + AsyncWrite + Unpin,
    D: AsyncRead + AsyncWrite + Unpin,
{
    match msg {
        Message::Text(text) => {
            let Ok(control) = serde_json::from_str::<Control>(&text) else {
                write_control_ws(
                    src,
                    &Control::Error {
                        message: "only WebRTC signaling control frames are allowed".into(),
                    },
                )
                .await
                .ok();
                return Ok(RelayDecision::Reject("non-control text frame rejected"));
            };
            if !is_allowed_relay_control(&control) {
                write_control_ws(
                    src,
                    &Control::Error {
                        message: "disallowed control frame on signaling relay".into(),
                    },
                )
                .await
                .ok();
                return Ok(RelayDecision::Reject("disallowed control frame rejected"));
            }
            if *relayed_frames >= max_frames {
                let err = Control::Error {
                    message: "signaling relay frame limit exceeded".into(),
                };
                write_control_ws(src, &err).await.ok();
                write_control_ws(dst, &err).await.ok();
                return Ok(RelayDecision::Reject("signaling relay frame limit exceeded"));
            }
            *relayed_frames += 1;
            dst.send(Message::Text(text)).await?;
            Ok(RelayDecision::Continue)
        }
        Message::Binary(_) => {
            write_control_ws(
                src,
                &Control::Error {
                    message: "binary frames are not allowed on signaling relay".into(),
                },
            )
            .await
            .ok();
            Ok(RelayDecision::Reject("binary frame rejected"))
        }
        Message::Close(_) => Ok(RelayDecision::Close),
        Message::Ping(bytes) => {
            if *relayed_frames >= max_frames {
                let err = Control::Error {
                    message: "signaling relay frame limit exceeded".into(),
                };
                write_control_ws(src, &err).await.ok();
                write_control_ws(dst, &err).await.ok();
                return Ok(RelayDecision::Reject("signaling relay frame limit exceeded"));
            }
            *relayed_frames += 1;
            dst.send(Message::Ping(bytes)).await?;
            Ok(RelayDecision::Continue)
        }
        Message::Pong(bytes) => {
            if *relayed_frames >= max_frames {
                let err = Control::Error {
                    message: "signaling relay frame limit exceeded".into(),
                };
                write_control_ws(src, &err).await.ok();
                write_control_ws(dst, &err).await.ok();
                return Ok(RelayDecision::Reject("signaling relay frame limit exceeded"));
            }
            *relayed_frames += 1;
            dst.send(Message::Pong(bytes)).await?;
            Ok(RelayDecision::Continue)
        }
        Message::Frame(_) => Ok(RelayDecision::Continue),
    }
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

    #[tokio::test]
    async fn reconnect_supersedes_old_registration_without_leaking_old_task() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("ws://{}/p2p", listener.local_addr()?);
            let rendezvous = tokio::spawn(serve_rendezvous(listener));

            let (mut server1, _) = connect_async(&url).await?;
            write_control_ws(
                &mut server1,
                &Control::RegisterServer {
                    session: "device-reconnect".into(),
                    secret: "secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server1).await?,
                Control::ServerRegistered { .. }
            ));

            // Reconnect with same credentials; old server1 must be closed promptly.
            let (mut server2, _) = connect_async(&url).await?;
            write_control_ws(
                &mut server2,
                &Control::RegisterServer {
                    session: "device-reconnect".into(),
                    secret: "secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server2).await?,
                Control::ServerRegistered { .. }
            ));

            // Old server1 connection should observe close/EOF immediately.
            let old_closed = tokio::time::timeout(Duration::from_secs(1), async {
                while let Some(msg) = server1.next().await {
                    match msg {
                        Ok(Message::Close(_)) | Err(_) => return true,
                        Ok(_) => {}
                    }
                }
                true
            })
            .await?;
            assert!(old_closed, "superseded server connection should close");
            drop(server1);

            // Give old task cleanup a moment; server2 must remain registered and receive offers.
            tokio::time::sleep(Duration::from_millis(30)).await;
            let (mut client, _) = connect_async(&url).await?;
            write_control_ws(
                &mut client,
                &Control::WebRtcOffer {
                    session: "device-reconnect".into(),
                    secret: "secret".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server2).await?,
                Control::IncomingWebRtc { .. }
            ));

            client.close(None).await.ok();
            server2.close(None).await.ok();
            rendezvous.abort();
            anyhow::Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn server_keepalive_pings_and_cleans_up_silent_connection() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("ws://{}/p2p", listener.local_addr()?);
            let config = RendezvousConfig {
                server_ping_interval: Duration::from_millis(40),
                server_idle_timeout: Duration::from_millis(140),
                ..Default::default()
            };
            let rendezvous = tokio::spawn(serve_rendezvous_with_config(listener, config));

            // Active server that answers pings stays registered past idle timeout.
            let (mut active_server, _) = connect_async(&url).await?;
            write_control_ws(
                &mut active_server,
                &Control::RegisterServer {
                    session: "active-dev".into(),
                    secret: "secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut active_server).await?,
                Control::ServerRegistered { .. }
            ));

            // Silent server registers and stops reading/answering pings.
            let (mut silent_server, _) = connect_async(&url).await?;
            write_control_ws(
                &mut silent_server,
                &Control::RegisterServer {
                    session: "silent-dev".into(),
                    secret: "secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut silent_server).await?,
                Control::ServerRegistered { .. }
            ));

            // Drive active_server's reader so it receives Ping and replies Pong for 220ms.
            let mut saw_ping = false;
            let deadline = tokio::time::Instant::now() + Duration::from_millis(240);
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(Ok(Message::Ping(payload)))) =
                    tokio::time::timeout(Duration::from_millis(30), active_server.next()).await
                {
                    saw_ping = true;
                    active_server.send(Message::Pong(payload)).await?;
                }
            }
            assert!(saw_ping, "rendezvous should send periodic Ping frames");

            // Silent server must have been evicted by idle timeout.
            let (mut client_silent, _) = connect_async(&url).await?;
            write_control_ws(
                &mut client_silent,
                &Control::WebRtcOffer {
                    session: "silent-dev".into(),
                    secret: "secret".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut client_silent).await?,
                Control::Error { message } if message.contains("not registered")
            ));

            // Active server must still be registered.
            let (mut client_active, _) = connect_async(&url).await?;
            write_control_ws(
                &mut client_active,
                &Control::WebRtcOffer {
                    session: "active-dev".into(),
                    secret: "secret".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut active_server).await?,
                Control::IncomingWebRtc { .. }
            ));

            drop(silent_server);
            rendezvous.abort();
            anyhow::Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn enforces_pending_per_session_quota_empty_sdp_and_connection_limit() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("ws://{}/p2p", listener.local_addr()?);
            let config = RendezvousConfig {
                max_concurrent_connections: 5,
                max_pending_per_session: 2,
                ..Default::default()
            };
            let rendezvous = tokio::spawn(serve_rendezvous_with_config(listener, config));

            let (mut server_a, _) = connect_async(&url).await?;
            write_control_ws(
                &mut server_a,
                &Control::RegisterServer {
                    session: "sess-a".into(),
                    secret: "sec-a".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server_a).await?,
                Control::ServerRegistered { .. }
            ));

            let (mut server_b, _) = connect_async(&url).await?;
            write_control_ws(
                &mut server_b,
                &Control::RegisterServer {
                    session: "sess-b".into(),
                    secret: "sec-b".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server_b).await?,
                Control::ServerRegistered { .. }
            ));

            // Empty / whitespace SDP must be rejected.
            let (mut empty_client, _) = connect_async(&url).await?;
            write_control_ws(
                &mut empty_client,
                &Control::WebRtcOffer {
                    session: "sess-a".into(),
                    secret: "sec-a".into(),
                    sdp: "   \r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut empty_client).await?,
                Control::Error { message } if message.contains("empty")
            ));
            drop(empty_client);
            tokio::time::sleep(Duration::from_millis(20)).await;

            // Fill per-session quota (2 pending offers) for sess-a.
            let (mut offer_a1, _) = connect_async(&url).await?;
            write_control_ws(
                &mut offer_a1,
                &Control::WebRtcOffer {
                    session: "sess-a".into(),
                    secret: "sec-a".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server_a).await?,
                Control::IncomingWebRtc { .. }
            ));

            let (mut offer_a2, _) = connect_async(&url).await?;
            write_control_ws(
                &mut offer_a2,
                &Control::WebRtcOffer {
                    session: "sess-a".into(),
                    secret: "sec-a".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server_a).await?,
                Control::IncomingWebRtc { .. }
            ));

            // 3rd offer for sess-a must hit per-session pending quota (uses 5th connection slot temporarily).
            let (mut offer_a3, _) = connect_async(&url).await?;
            write_control_ws(
                &mut offer_a3,
                &Control::WebRtcOffer {
                    session: "sess-a".into(),
                    secret: "sec-a".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut offer_a3).await?,
                Control::Error { message } if message.contains("this device")
            ));
            drop(offer_a3);
            tokio::time::sleep(Duration::from_millis(20)).await;

            // sess-b can still enqueue an offer even though sess-a is at per-session quota.
            // Now 5 concurrent connections are held: server_a, server_b, offer_a1, offer_a2, offer_b1.
            let (mut offer_b1, _) = connect_async(&url).await?;
            write_control_ws(
                &mut offer_b1,
                &Control::WebRtcOffer {
                    session: "sess-b".into(),
                    secret: "sec-b".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server_b).await?,
                Control::IncomingWebRtc { .. }
            ));

            // 6th concurrent connection must be dropped immediately by global connection semaphore.
            let over_limit = connect_async(&url).await;
            assert!(
                over_limit.is_err(),
                "connection beyond max_concurrent_connections should be dropped"
            );

            // Closing server_b frees a permit so a new connection succeeds.
            server_b.close(None).await.ok();
            drop(server_b);
            tokio::time::sleep(Duration::from_millis(30)).await;
            let (mut server_c, _) = connect_async(&url).await?;
            write_control_ws(
                &mut server_c,
                &Control::RegisterServer {
                    session: "sess-c".into(),
                    secret: "sec-c".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server_c).await?,
                Control::ServerRegistered { .. }
            ));

            drop((server_a, server_c, offer_a1, offer_a2, offer_b1));
            rendezvous.abort();
            anyhow::Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn relay_rejects_binary_disallowed_control_and_frame_flood() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("ws://{}/p2p", listener.local_addr()?);
            let config = RendezvousConfig {
                max_relay_frames: 3,
                ..Default::default()
            };
            let rendezvous = tokio::spawn(serve_rendezvous_with_config(listener, config));

            let (mut server, _) = connect_async(&url).await?;
            write_control_ws(
                &mut server,
                &Control::RegisterServer {
                    session: "relay-dev".into(),
                    secret: "secret".into(),
                },
            )
            .await?;
            assert!(matches!(
                read_control_ws(&mut server).await?,
                Control::ServerRegistered { .. }
            ));

            type ClientWs = WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;
            async fn pair_session(
                url: &str,
                server: &mut ClientWs,
            ) -> Result<(ClientWs, ClientWs)> {
                let (mut client, _) = connect_async(url).await?;
                write_control_ws(
                    &mut client,
                    &Control::WebRtcOffer {
                        session: "relay-dev".into(),
                        secret: "secret".into(),
                        sdp: "v=0\r\n".into(),
                    },
                )
                .await?;
                let Control::IncomingWebRtc { signal_id, .. } = read_control_ws(server).await?
                else {
                    anyhow::bail!("expected incoming_webrtc");
                };
                let (mut peer, _) = connect_async(url).await?;
                write_control_ws(
                    &mut peer,
                    &Control::AcceptWebRtc {
                        session: "relay-dev".into(),
                        secret: "secret".into(),
                        signal_id,
                    },
                )
                .await?;
                Ok((client, peer))
            }

            // 1. Binary frame is rejected and not forwarded.
            {
                let (mut client, mut peer) = pair_session(&url, &mut server).await?;
                client.send(Message::Binary(vec![1, 2, 3, 4])).await?;
                assert!(matches!(
                    read_control_ws(&mut client).await?,
                    Control::Error { message } if message.contains("binary")
                ));
                let peer_msg = peer.next().await;
                assert!(
                    !matches!(peer_msg, Some(Ok(Message::Binary(_)))),
                    "binary payload must never be forwarded"
                );
            }

            // 2. Non-signaling control frame (e.g. RegisterServer) is rejected.
            {
                let (mut client, mut peer) = pair_session(&url, &mut server).await?;
                write_control_ws(
                    &mut client,
                    &Control::RegisterServer {
                        session: "x".into(),
                        secret: "y".into(),
                    },
                )
                .await?;
                assert!(matches!(
                    read_control_ws(&mut client).await?,
                    Control::Error { message } if message.contains("disallowed")
                ));
                let peer_msg = peer.next().await;
                assert!(
                    !matches!(peer_msg, Some(Ok(Message::Text(_)))),
                    "disallowed control frame must never be forwarded"
                );
            }

            // 3. Arbitrary non-control text (e.g. direct data tunnel attempt) is rejected.
            {
                let (mut client, mut peer) = pair_session(&url, &mut server).await?;
                client
                    .send(Message::Text("{\"hello\":\"tunnel\"}".into()))
                    .await?;
                assert!(matches!(
                    read_control_ws(&mut client).await?,
                    Control::Error { message } if message.contains("signaling control")
                ));
                let peer_msg = peer.next().await;
                assert!(
                    !matches!(peer_msg, Some(Ok(Message::Text(_)))),
                    "non-control text must never be forwarded"
                );
            }

            // 4. Relay enforces max_relay_frames = 3.
            {
                let (mut client, mut peer) = pair_session(&url, &mut server).await?;
                for i in 0..3 {
                    write_control_ws(
                        &mut client,
                        &Control::WebRtcCandidate {
                            candidate: serde_json::json!({ "candidate": format!("c-{i}") }),
                        },
                    )
                    .await?;
                    assert!(matches!(
                        read_control_ws(&mut peer).await?,
                        Control::WebRtcCandidate { .. }
                    ));
                }
                // 4th frame exceeds limit and fails cleanly.
                write_control_ws(
                    &mut client,
                    &Control::WebRtcCandidate {
                        candidate: serde_json::json!({ "candidate": "c-overflow" }),
                    },
                )
                .await?;
                assert!(matches!(
                    read_control_ws(&mut client).await?,
                    Control::Error { message } if message.contains("limit")
                ));
                assert!(matches!(
                    read_control_ws(&mut peer).await?,
                    Control::Error { message } if message.contains("limit")
                ));
            }

            rendezvous.abort();
            anyhow::Ok(())
        })
        .await?
    }
}
