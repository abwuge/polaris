use std::collections::HashMap;
use std::net::Ipv6Addr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::{future::BoxFuture, SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;

pub type ConnectionHandler = Arc<
    dyn Fn(mpsc::Receiver<String>, mpsc::Sender<String>) -> BoxFuture<'static, ()> + Send + Sync,
>;

type RootWs = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_WS_MESSAGE_BYTES: usize = 256 * 1024;
const CONTROL_PING_INTERVAL: Duration = Duration::from_secs(30);
const CONTROL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(30);
const MAX_CONCURRENT_PEERS: usize = 32;
const PEER_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
const WEBRTC_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

const DC_CHUNK_CHARS: usize = 4096;
const DC_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const DC_MAX_CHUNKS: usize = DC_MAX_MESSAGE_BYTES / DC_CHUNK_CHARS;
const DC_MAX_PARTIALS: usize = 32;
const DC_MAX_TOTAL_PARTIAL_BYTES: usize = 32 * 1024 * 1024;
const DC_PARTIAL_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
struct TransportConfig {
    ws_connect_timeout: Duration,
    control_ping_interval: Duration,
    control_idle_timeout: Duration,
    reconnect_initial_backoff: Duration,
    reconnect_max_backoff: Duration,
    max_concurrent_peers: usize,
    peer_shutdown_grace: Duration,
    webrtc_handshake_timeout: Duration,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            ws_connect_timeout: WS_CONNECT_TIMEOUT,
            control_ping_interval: CONTROL_PING_INTERVAL,
            control_idle_timeout: CONTROL_IDLE_TIMEOUT,
            reconnect_initial_backoff: RECONNECT_INITIAL_BACKOFF,
            reconnect_max_backoff: RECONNECT_MAX_BACKOFF,
            max_concurrent_peers: MAX_CONCURRENT_PEERS,
            peer_shutdown_grace: PEER_SHUTDOWN_GRACE,
            webrtc_handshake_timeout: WEBRTC_HANDSHAKE_TIMEOUT,
        }
    }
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

#[derive(Serialize, Deserialize)]
struct DataChunk {
    polaris_chunk: u64,
    index: usize,
    total: usize,
    data: String,
}

struct PartialChunks {
    parts: Vec<Option<String>>,
    received: usize,
    bytes: usize,
    updated_at: Instant,
    seq: u64,
}

struct ChunkReassembler {
    partials: HashMap<u64, PartialChunks>,
    total_bytes: usize,
    next_seq: u64,
    max_message_bytes: usize,
    max_partials: usize,
    max_total_bytes: usize,
    max_chunks: usize,
    ttl: Duration,
}

impl ChunkReassembler {
    fn new() -> Self {
        Self::with_limits(
            DC_MAX_MESSAGE_BYTES,
            DC_MAX_PARTIALS,
            DC_MAX_TOTAL_PARTIAL_BYTES,
            DC_MAX_CHUNKS,
            DC_PARTIAL_TTL,
        )
    }

    fn with_limits(
        max_message_bytes: usize,
        max_partials: usize,
        max_total_bytes: usize,
        max_chunks: usize,
        ttl: Duration,
    ) -> Self {
        Self {
            partials: HashMap::new(),
            total_bytes: 0,
            next_seq: 1,
            max_message_bytes,
            max_partials,
            max_total_bytes,
            max_chunks,
            ttl,
        }
    }

    fn remove_partial(&mut self, id: u64) -> Option<PartialChunks> {
        let removed = self.partials.remove(&id)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        Some(removed)
    }

    fn evict_expired(&mut self, now: Instant) {
        let expired: Vec<u64> = self
            .partials
            .iter()
            .filter_map(|(&id, entry)| {
                (now.saturating_duration_since(entry.updated_at) >= self.ttl).then_some(id)
            })
            .collect();
        for id in expired {
            self.remove_partial(id);
        }
    }

    fn evict_oldest(&mut self, exclude_id: Option<u64>) -> bool {
        let oldest = self
            .partials
            .iter()
            .filter(|(&id, _)| Some(id) != exclude_id)
            .min_by_key(|(_, entry)| entry.seq)
            .map(|(&id, _)| id);
        if let Some(id) = oldest {
            self.remove_partial(id);
            true
        } else {
            false
        }
    }

    fn reassemble(&mut self, text: String) -> Option<String> {
        self.reassemble_at(text, Instant::now())
    }

    fn reassemble_at(&mut self, text: String, now: Instant) -> Option<String> {
        if !text.starts_with("{\"polaris_chunk\":") {
            if text.len() > self.max_message_bytes {
                warn!(
                    "dropping oversized non-chunked datachannel message ({} bytes)",
                    text.len()
                );
                return None;
            }
            return Some(text);
        }
        let Ok(chunk) = serde_json::from_str::<DataChunk>(&text) else {
            warn!("dropping malformed datachannel chunk frame");
            return None;
        };
        if chunk.total == 0 || chunk.index >= chunk.total || chunk.total > self.max_chunks {
            return None;
        }
        let chunk_bytes = chunk.data.len();
        if chunk_bytes > self.max_message_bytes {
            return None;
        }

        self.evict_expired(now);

        if let Some(entry) = self.partials.get_mut(&chunk.polaris_chunk) {
            if entry.parts.len() != chunk.total {
                self.remove_partial(chunk.polaris_chunk);
                return None;
            }
            if entry.parts[chunk.index].is_some() {
                entry.updated_at = now;
                return None;
            }
            if entry.bytes.saturating_add(chunk_bytes) > self.max_message_bytes {
                self.remove_partial(chunk.polaris_chunk);
                return None;
            }
        } else {
            while self.partials.len() >= self.max_partials {
                if !self.evict_oldest(None) {
                    return None;
                }
            }
        }

        while self.total_bytes.saturating_add(chunk_bytes) > self.max_total_bytes {
            if !self.evict_oldest(Some(chunk.polaris_chunk)) {
                self.remove_partial(chunk.polaris_chunk);
                return None;
            }
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let entry = self
            .partials
            .entry(chunk.polaris_chunk)
            .or_insert_with(|| PartialChunks {
                parts: vec![None; chunk.total],
                received: 0,
                bytes: 0,
                updated_at: now,
                seq,
            });
        entry.parts[chunk.index] = Some(chunk.data);
        entry.received += 1;
        entry.bytes += chunk_bytes;
        entry.updated_at = now;
        self.total_bytes += chunk_bytes;

        if entry.received == chunk.total {
            let complete = self.remove_partial(chunk.polaris_chunk)?;
            let mut out = String::with_capacity(complete.bytes);
            for part in complete.parts {
                out.push_str(&part?);
            }
            return Some(out);
        }
        None
    }
}

/// Derive opaque P2P signaling session & secret from the device token so the
/// rendezvous server never sees or logs the raw device auth token.
pub fn derive_credentials(device_token: &str) -> (String, String) {
    let session = format!(
        "{:x}",
        Sha256::digest(format!("polaris-p2p-session:{device_token}"))
    );
    let secret = format!(
        "{:x}",
        Sha256::digest(format!("polaris-p2p-secret:{device_token}"))
    );
    (session[..32].to_string(), secret)
}

fn session_tag(session: &str) -> &str {
    &session[..session.len().min(8)]
}

pub fn normalize_rendezvous_url(input: &str) -> String {
    let trimmed = input.trim();
    let url = if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        trimmed.to_string()
    } else if is_local_rendezvous(trimmed) {
        let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
        if authority.parse::<Ipv6Addr>().is_ok() {
            let suffix = &trimmed[authority.len()..];
            format!("ws://[{authority}]{suffix}")
        } else {
            format!("ws://{trimmed}")
        }
    } else {
        format!("wss://{trimmed}")
    };

    let Some(rest) = url
        .strip_prefix("ws://")
        .or_else(|| url.strip_prefix("wss://"))
    else {
        return url;
    };
    if rest.contains('/') {
        url
    } else {
        format!("{url}/p2p")
    }
}

enum ControlLoopExit {
    Disconnected,
    Shutdown,
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    loop {
        if shutdown.changed().await.is_err() || *shutdown.borrow() {
            return;
        }
    }
}

pub async fn run_server_registration(
    rendezvous: String,
    device_token: String,
    handle_connection: ConnectionHandler,
) {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    run_server_registration_until(rendezvous, device_token, handle_connection, shutdown_rx).await;
    drop(shutdown_tx);
}

pub async fn run_server_registration_until(
    rendezvous: String,
    device_token: String,
    handle_connection: ConnectionHandler,
    shutdown: watch::Receiver<bool>,
) {
    run_server_registration_with_config(
        rendezvous,
        device_token,
        handle_connection,
        shutdown,
        TransportConfig::default(),
    )
    .await;
}

async fn run_server_registration_with_config(
    rendezvous: String,
    device_token: String,
    handle_connection: ConnectionHandler,
    mut shutdown: watch::Receiver<bool>,
    config: TransportConfig,
) {
    install_rustls_provider();
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    let (session, secret) = derive_credentials(&device_token);
    let peer_semaphore = Arc::new(Semaphore::new(config.max_concurrent_peers));
    let mut peer_tasks = JoinSet::new();
    let mut backoff = config.reconnect_initial_backoff;

    loop {
        if *shutdown.borrow() {
            break;
        }
        let mut registered = false;
        let outcome = server_control_loop(
            &rendezvous,
            &session,
            &secret,
            handle_connection.clone(),
            &mut registered,
            &peer_semaphore,
            &mut peer_tasks,
            &mut shutdown,
            &config,
        )
        .await;

        match outcome {
            Ok(ControlLoopExit::Shutdown) => break,
            Ok(ControlLoopExit::Disconnected) => {
                if registered {
                    backoff = config.reconnect_initial_backoff;
                }
                warn!("p2p registration ended; reconnecting in {backoff:?}");
            }
            Err(e) => {
                if *shutdown.borrow() {
                    break;
                }
                if registered {
                    backoff = config.reconnect_initial_backoff;
                }
                warn!("p2p registration failed: {e:#}; reconnecting in {backoff:?}");
            }
        }

        let shutdown_now = tokio::select! {
            _ = tokio::time::sleep(backoff) => false,
            _ = wait_for_shutdown(&mut shutdown) => true,
        };
        if shutdown_now {
            break;
        }
        backoff = backoff
            .saturating_mul(2)
            .min(config.reconnect_max_backoff);
    }

    if !peer_tasks.is_empty() {
        let _ = tokio::time::timeout(config.peer_shutdown_grace, async {
            while peer_tasks.join_next().await.is_some() {}
        })
        .await;
        peer_tasks.shutdown().await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn server_control_loop(
    rendezvous: &str,
    session: &str,
    secret: &str,
    handle_connection: ConnectionHandler,
    registered: &mut bool,
    peer_semaphore: &Arc<Semaphore>,
    peer_tasks: &mut JoinSet<()>,
    shutdown: &mut watch::Receiver<bool>,
    config: &TransportConfig,
) -> Result<ControlLoopExit> {
    let mut ws = tokio::select! {
        res = connect_rendezvous(rendezvous, config.ws_connect_timeout) => res?,
        _ = wait_for_shutdown(shutdown) => return Ok(ControlLoopExit::Shutdown),
    };

    let register_result = tokio::select! {
        res = tokio::time::timeout(config.ws_connect_timeout, async {
            write_control_ws(
                &mut ws,
                &Control::RegisterServer {
                    session: session.to_string(),
                    secret: secret.to_string(),
                },
            )
            .await?;
            read_control_ws(&mut ws).await
        }) => res,
        _ = wait_for_shutdown(shutdown) => {
            let _ = ws.close(None).await;
            return Ok(ControlLoopExit::Shutdown);
        }
    };

    match register_result.context("p2p registration handshake timed out")?? {
        Control::ServerRegistered { session } => {
            *registered = true;
            info!(
                "p2p registered session={}..; root={rendezvous}",
                session_tag(&session)
            );
        }
        Control::Error { message } => anyhow::bail!("{message}"),
        other => anyhow::bail!("unexpected p2p registration response: {other:?}"),
    }

    let mut last_activity = tokio::time::Instant::now();
    let mut ping_interval = tokio::time::interval_at(
        last_activity + config.control_ping_interval,
        config.control_ping_interval,
    );
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let idle_sleep = tokio::time::sleep_until(last_activity + config.control_idle_timeout);
    tokio::pin!(idle_sleep);

    loop {
        tokio::select! {
            _ = wait_for_shutdown(shutdown) => {
                let _ = ws.close(None).await;
                return Ok(ControlLoopExit::Shutdown);
            }
            _ = ping_interval.tick() => {
                if last_activity.elapsed() >= config.control_idle_timeout {
                    warn!("p2p control connection idle timeout; reconnecting");
                    let _ = ws.close(None).await;
                    break;
                }
                if ws.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
            _ = &mut idle_sleep => {
                warn!("p2p control connection timed out waiting for pong/activity; reconnecting");
                let _ = ws.close(None).await;
                break;
            }
            msg = ws.next() => {
                let Some(msg) = msg else {
                    break;
                };
                match msg? {
                    Message::Text(text) => {
                        last_activity = tokio::time::Instant::now();
                        idle_sleep
                            .as_mut()
                            .reset(last_activity + config.control_idle_timeout);
                        match serde_json::from_str::<Control>(&text)? {
                            Control::IncomingWebRtc {
                                session,
                                signal_id,
                                sdp,
                            } => {
                                while peer_tasks.try_join_next().is_some() {}
                                let Ok(permit) = peer_semaphore.clone().try_acquire_owned() else {
                                    warn!(
                                        "webrtc peer connection limit reached ({}); rejecting offer",
                                        config.max_concurrent_peers
                                    );
                                    continue;
                                };
                                let rendezvous = rendezvous.to_string();
                                let secret = secret.to_string();
                                let handle_connection = handle_connection.clone();
                                let peer_shutdown = shutdown.clone();
                                let peer_config = config.clone();
                                peer_tasks.spawn(async move {
                                    if let Err(e) = accept_webrtc_offer(
                                        rendezvous,
                                        session,
                                        secret,
                                        signal_id,
                                        sdp,
                                        handle_connection,
                                        permit,
                                        peer_shutdown,
                                        peer_config,
                                    )
                                    .await
                                    {
                                        warn!("accepting webrtc direct connection failed: {e:#}");
                                    }
                                });
                            }
                            Control::Error { message } => anyhow::bail!("p2p root error: {message}"),
                            other => warn!("ignoring p2p control frame: {other:?}"),
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) => {
                        last_activity = tokio::time::Instant::now();
                        idle_sleep
                            .as_mut()
                            .reset(last_activity + config.control_idle_timeout);
                        if ws.flush().await.is_err() {
                            break;
                        }
                    }
                    Message::Pong(_) => {
                        last_activity = tokio::time::Instant::now();
                        idle_sleep
                            .as_mut()
                            .reset(last_activity + config.control_idle_timeout);
                    }
                    other => warn!("ignoring non-control p2p frame: {other:?}"),
                }
            }
        }
    }

    Ok(ControlLoopExit::Disconnected)
}

#[allow(clippy::too_many_arguments)]
async fn accept_webrtc_offer(
    rendezvous: String,
    session: String,
    secret: String,
    signal_id: String,
    offer_sdp: String,
    handle_connection: ConnectionHandler,
    _peer_permit: OwnedSemaphorePermit,
    mut shutdown: watch::Receiver<bool>,
    config: TransportConfig,
) -> Result<()> {
    if *shutdown.borrow() {
        return Ok(());
    }
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    let mut signal_ws = tokio::select! {
        res = connect_rendezvous(&rendezvous, config.ws_connect_timeout) => res?,
        _ = wait_for_shutdown(&mut shutdown) => return Ok(()),
    };

    let accept_frame = Control::AcceptWebRtc {
        session,
        secret,
        signal_id,
    };
    tokio::select! {
        res = tokio::time::timeout(
            config.ws_connect_timeout,
            write_control_ws(&mut signal_ws, &accept_frame),
        ) => res.context("sending accept_webrtc timed out")??,
        _ = wait_for_shutdown(&mut shutdown) => {
            let _ = signal_ws.close(None).await;
            return Ok(());
        }
    }

    let api = APIBuilder::new().build();
    let pc = Arc::new(
        api.new_peer_connection(RTCConfiguration {
            ice_servers: vec![RTCIceServer {
                urls: vec!["stun:stun.l.google.com:19302".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .await?,
    );

    let (mut signal_sink, mut signal_stream) = signal_ws.split();
    let (signal_tx, mut signal_rx) = mpsc::channel::<Control>(32);
    let signal_writer = tokio::spawn(async move {
        while let Some(frame) = signal_rx.recv().await {
            let text = match serde_json::to_string(&frame) {
                Ok(text) => text,
                Err(e) => {
                    warn!("encoding webrtc signal failed: {e}");
                    continue;
                }
            };
            if signal_sink.send(Message::Text(text)).await.is_err() {
                break;
            }
        }
        let _ = signal_sink.close().await;
    });

    let (ice_tx, mut ice_rx) = mpsc::channel::<Control>(32);
    let signal_for_ice = ice_tx.clone();
    pc.on_ice_candidate(Box::new(move |candidate| {
        let signal_tx = signal_for_ice.clone();
        Box::pin(async move {
            let Some(candidate) = candidate else {
                return;
            };
            let Ok(candidate) = candidate.to_json() else {
                return;
            };
            let Ok(candidate) = serde_json::to_value(candidate) else {
                return;
            };
            let _ = signal_tx.send(Control::WebRtcCandidate { candidate }).await;
        })
    }));

    let (done_tx, mut done_rx) = mpsc::channel::<()>(1);
    let connected = Arc::new(Notify::new());
    let dc_accepted = Arc::new(AtomicBool::new(false));
    let done_for_state = done_tx.clone();
    pc.on_peer_connection_state_change(Box::new(move |state| {
        let done_tx = done_for_state.clone();
        Box::pin(async move {
            if matches!(
                state,
                RTCPeerConnectionState::Failed
                    | RTCPeerConnectionState::Disconnected
                    | RTCPeerConnectionState::Closed
            ) {
                let _ = done_tx.try_send(());
            }
        })
    }));

    let handler_for_dc = handle_connection;
    let done_for_dc = done_tx.clone();
    let connected_for_dc = connected.clone();
    let dc_accepted_for_cb = dc_accepted.clone();
    let shutdown_for_dc = shutdown.clone();
    pc.on_data_channel(Box::new(move |dc| {
        let handle_connection = handler_for_dc.clone();
        let done_tx = done_for_dc.clone();
        let connected = connected_for_dc.clone();
        let dc_accepted = dc_accepted_for_cb.clone();
        let shutdown = shutdown_for_dc.clone();
        Box::pin(async move {
            if dc.label() == "polaris" {
                if dc_accepted
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    connected.notify_one();
                    tokio::spawn(run_data_channel_connection(
                        dc,
                        handle_connection,
                        done_tx,
                        shutdown,
                    ));
                } else {
                    warn!("rejecting duplicate polaris data channel on peer connection");
                    reject_extra_data_channel(dc);
                }
            } else {
                reject_extra_data_channel(dc);
            }
        })
    }));

    if let Err(err) = async {
        pc.set_remote_description(RTCSessionDescription::offer(offer_sdp)?)
            .await?;
        let answer = pc.create_answer(None).await?;
        pc.set_local_description(answer).await?;
        let answer = pc
            .local_description()
            .await
            .ok_or_else(|| anyhow::anyhow!("webrtc local answer missing"))?;

        signal_tx
            .send(Control::WebRtcAnswer { sdp: answer.sdp })
            .await
            .map_err(|_| anyhow::anyhow!("webrtc signaling closed before answer"))?;
        signal_tx
            .send(Control::WebRtcComplete {
                status: "answer_sent".into(),
            })
            .await
            .ok();
        anyhow::Ok(())
    }
    .await
    {
        drop(signal_tx);
        let _ = signal_writer.await;
        let _ = pc.close().await;
        return Err(err);
    }

    let signal_for_ice = signal_tx.clone();
    let ice_pump = tokio::spawn(async move {
        while let Some(candidate) = ice_rx.recv().await {
            if signal_for_ice.send(candidate).await.is_err() {
                break;
            }
        }
    });

    let pc_for_signal = pc.clone();
    let signal_reader = tokio::spawn(async move {
        while let Some(msg) = signal_stream.next().await {
            match msg {
                Ok(Message::Text(text)) => match serde_json::from_str::<Control>(&text) {
                    Ok(Control::WebRtcCandidate { candidate }) => {
                        match serde_json::from_value::<RTCIceCandidateInit>(candidate) {
                            Ok(candidate) => {
                                if let Err(e) = pc_for_signal.add_ice_candidate(candidate).await {
                                    warn!("adding remote webrtc candidate failed: {e}");
                                }
                            }
                            Err(e) => warn!("decoding remote webrtc candidate failed: {e}"),
                        }
                    }
                    Ok(Control::Error { message }) => {
                        warn!("webrtc signaling error: {message}");
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => warn!("decoding webrtc signal failed: {e}"),
                },
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
    });

    drop(done_tx);

    // Wait for the DataChannel to open within handshake timeout, then release signaling resources.
    let opened = tokio::select! {
        _ = connected.notified() => true,
        _ = done_rx.recv() => false,
        _ = wait_for_shutdown(&mut shutdown) => false,
        _ = tokio::time::sleep(config.webrtc_handshake_timeout) => {
            warn!("webrtc handshake timed out waiting for data channel");
            false
        }
    };

    drop(signal_tx);
    ice_pump.abort();
    signal_reader.abort();
    let _ = signal_writer.await;

    if opened && !*shutdown.borrow() {
        tokio::select! {
            _ = done_rx.recv() => {}
            _ = wait_for_shutdown(&mut shutdown) => {}
        }
    }
    let _ = pc.close().await;
    Ok(())
}

fn reject_extra_data_channel(dc: Arc<RTCDataChannel>) {
    let dc_for_open = dc.clone();
    dc.on_open(Box::new(move || {
        let dc = dc_for_open.clone();
        Box::pin(async move {
            let _ = dc.close().await;
        })
    }));
    tokio::spawn(async move {
        let _ = dc.close().await;
    });
}

async fn run_data_channel_connection(
    dc: Arc<RTCDataChannel>,
    handle_connection: ConnectionHandler,
    done_tx: mpsc::Sender<()>,
    mut shutdown: watch::Receiver<bool>,
) {
    let (in_tx, in_rx) = mpsc::channel::<String>(1);
    let incoming = Arc::new(StdMutex::new(Some(in_tx)));
    let (raw_out_tx, mut raw_out_rx) = mpsc::channel::<String>(1);
    let reassembler = Arc::new(StdMutex::new(ChunkReassembler::new()));

    let incoming_message = incoming.clone();
    let reassembler_in = reassembler.clone();
    dc.on_message(Box::new(move |msg: DataChannelMessage| {
        let incoming = incoming_message.clone();
        let reassembler = reassembler_in.clone();
        Box::pin(async move {
            if !msg.is_string {
                return;
            }
            let Ok(text) = String::from_utf8(msg.data.to_vec()) else {
                return;
            };
            let full = {
                let mut guard = reassembler.lock().unwrap_or_else(|e| e.into_inner());
                guard.reassemble(text)
            };
            if let Some(full) = full {
                let sender = incoming.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(sender) = sender {
                    let _ = sender.send(full).await;
                }
            }
        })
    }));

    let incoming_close = incoming.clone();
    let done_tx_close = done_tx.clone();
    dc.on_close(Box::new(move || {
        let incoming = incoming_close.clone();
        let done_tx = done_tx_close.clone();
        Box::pin(async move {
            incoming.lock().unwrap_or_else(|e| e.into_inner()).take();
            let _ = done_tx.try_send(());
        })
    }));

    let dc_writer = dc.clone();
    let next_chunk_id = AtomicU64::new(1);
    let drained = Arc::new(Notify::new());
    let wake = drained.clone();
    dc_writer
        .set_buffered_amount_low_threshold(256 * 1024)
        .await;
    dc_writer
        .on_buffered_amount_low(Box::new(move || {
            wake.notify_one();
            Box::pin(async {})
        }))
        .await;
    let mut writer_handle = tokio::spawn(async move {
        'writer: while let Some(text) = raw_out_rx.recv().await {
            let frames = match split_for_datachannel(text, &next_chunk_id) {
                Ok(frames) => frames,
                Err(e) => {
                    warn!("dropping outgoing datachannel message: {e:#}");
                    continue;
                }
            };
            for frame in frames {
                while dc_writer.buffered_amount().await > 512 * 1024 {
                    if tokio::time::timeout(Duration::from_secs(15), drained.notified())
                        .await
                        .is_err()
                    {
                        break 'writer;
                    }
                }
                if dc_writer.send_text(frame).await.is_err() {
                    break 'writer;
                }
            }
        }
        let _ = dc_writer.close().await;
    });

    let shutdown_triggered = tokio::select! {
        _ = handle_connection(in_rx, raw_out_tx) => false,
        _ = wait_for_shutdown(&mut shutdown) => true,
    };

    incoming.lock().unwrap_or_else(|e| e.into_inner()).take();
    if shutdown_triggered {
        writer_handle.abort();
    } else {
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut writer_handle).await;
        writer_handle.abort();
    }
    let _ = dc.close().await;
    let _ = done_tx.try_send(());
}

fn split_for_datachannel(text: String, next_id: &AtomicU64) -> Result<Vec<String>> {
    if text.len() > DC_MAX_MESSAGE_BYTES {
        anyhow::bail!(
            "outgoing datachannel message exceeds {} bytes",
            DC_MAX_MESSAGE_BYTES
        );
    }
    if text.len() <= 16_384 {
        return Ok(vec![text]);
    }
    let total = text.chars().count().div_ceil(DC_CHUNK_CHARS);
    if total > DC_MAX_CHUNKS {
        anyhow::bail!(
            "outgoing datachannel message exceeds {} chunks",
            DC_MAX_CHUNKS
        );
    }
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let mut frames = Vec::with_capacity(total);
    let mut offset = 0;
    for index in 0..total {
        let part: String = text[offset..].chars().take(DC_CHUNK_CHARS).collect();
        offset += part.len();
        frames.push(
            serde_json::to_string(&DataChunk {
                polaris_chunk: id,
                index,
                total,
                data: part,
            })
            .expect("data channel chunks contain only strings and integers"),
        );
    }
    Ok(frames)
}

fn ws_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(MAX_WS_MESSAGE_BYTES),
        max_frame_size: Some(MAX_WS_MESSAGE_BYTES),
        ..Default::default()
    }
}

async fn connect_rendezvous(url: &str, timeout: Duration) -> Result<RootWs> {
    let (ws, _) = tokio::time::timeout(
        timeout,
        connect_async_with_config(url, Some(ws_config()), false),
    )
    .await
    .with_context(|| format!("connecting p2p root {url} timed out"))?
    .with_context(|| format!("connecting p2p root {url}"))?;
    Ok(ws)
}

async fn read_control_ws<S>(ws: &mut WebSocketStream<S>) -> Result<Control>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(text) => {
                return serde_json::from_str(&text)
                    .with_context(|| format!("invalid p2p control frame: {text}"));
            }
            Message::Close(_) => anyhow::bail!("p2p websocket closed"),
            Message::Ping(_) | Message::Pong(_) => {}
            other => anyhow::bail!("expected p2p control text frame, got {other:?}"),
        }
    }
    anyhow::bail!("p2p websocket closed")
}

async fn write_control_ws<S>(ws: &mut WebSocketStream<S>, frame: &Control) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ws.send(Message::Text(serde_json::to_string(frame)?))
        .await?;
    Ok(())
}

fn is_local_rendezvous(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(parsed) = url::Url::parse(&format!("ws://{trimmed}")) {
        return match parsed.host() {
            Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
    }
    let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    authority
        .parse::<Ipv6Addr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn install_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    #[test]
    fn chunks_preserve_multibyte_frames_and_deliver_exactly_once() {
        let next_id = AtomicU64::new(1);
        let mut reassembler = ChunkReassembler::new();
        for text in ["hello".to_owned(), "abc😀记忆".repeat(5000)] {
            let frames = split_for_datachannel(text.clone(), &next_id).unwrap();
            let result: Vec<_> = frames
                .into_iter()
                .filter_map(|frame| reassembler.reassemble(frame))
                .collect();
            assert_eq!(result, vec![text]);
            assert!(reassembler.partials.is_empty());
            assert_eq!(reassembler.total_bytes, 0);
        }
    }

    #[test]
    fn is_local_rendezvous_rejects_spoofed_hosts_and_accepts_loopback() {
        for local in [
            "localhost",
            "LOCALHOST:7777",
            "localhost:7777/p2p",
            "127.0.0.1",
            "127.0.0.1:7777/p2p",
            "127.10.20.30:8080",
            "[::1]",
            "[::1]:7777/p2p",
            "::1",
        ] {
            assert!(
                is_local_rendezvous(local),
                "{local} should be recognized as local"
            );
            assert!(
                normalize_rendezvous_url(local).starts_with("ws://"),
                "{local} should normalize to ws://"
            );
        }
        assert_eq!(normalize_rendezvous_url("::1"), "ws://[::1]/p2p");

        for remote in [
            "localhost.evil.com",
            "localhost.evil.com:7777/p2p",
            "127.evil.com",
            "127.0.0.1.evil.com:7777",
            "localhost@evil.com",
            "127.0.0.1@evil.com/p2p",
            "[::1].evil.com",
            "::1.evil.com",
            "::1:7777",
            "example.com",
            "192.168.1.10:7777",
        ] {
            assert!(
                !is_local_rendezvous(remote),
                "{remote} must NOT be treated as local"
            );
            assert!(
                normalize_rendezvous_url(remote).starts_with("wss://"),
                "{remote} must stay wss://"
            );
        }
    }

    #[test]
    fn reassembler_enforces_limits_evicts_oldest_and_expires_stale_partials() {
        let now = Instant::now();
        let mut r = ChunkReassembler::with_limits(
            64,
            2,
            96,
            DC_MAX_CHUNKS,
            Duration::from_secs(10),
        );

        // Non-chunked message over max_message_bytes is dropped.
        assert_eq!(r.reassemble_at("a".repeat(65), now), None);
        assert_eq!(r.reassemble_at("ok".to_string(), now), Some("ok".to_string()));

        // Malformed chunk frames starting with {"polaris_chunk": must be dropped, never passed through.
        for bad in [
            "{\"polaris_chunk\":1,\"index\":0,\"total\":2,\"data\":\"unterminated",
            "{\"polaris_chunk\":1,\"index\":0,\"total\":0,\"data\":\"x\"}",
            "{\"polaris_chunk\":1,\"index\":2,\"total\":2,\"data\":\"x\"}",
            "{\"polaris_chunk\":1,\"index\":0,\"total\":4097,\"data\":\"x\"}",
            "{\"polaris_chunk\":\"abc\",\"index\":0,\"total\":2,\"data\":\"x\"}",
        ] {
            assert_eq!(
                r.reassemble_at(bad.to_string(), now),
                None,
                "malformed frame must be dropped: {bad}"
            );
        }

        // Fill max_partials (2) with incomplete messages; a 3rd message must evict the oldest instead of DoS.
        let chunk = |id: u64, index: usize, total: usize, data: &str| {
            serde_json::to_string(&DataChunk {
                polaris_chunk: id,
                index,
                total,
                data: data.to_string(),
            })
            .unwrap()
        };
        assert_eq!(r.reassemble_at(chunk(1, 0, 2, &"a".repeat(40)), now), None);
        assert_eq!(r.reassemble_at(chunk(2, 0, 2, &"b".repeat(40)), now), None);
        assert_eq!(r.partials.len(), 2);
        assert_eq!(r.total_bytes, 80);

        // Message 3 evicts oldest (id=1) and completes cleanly while id=2 stays within 96B budget (40 + 25 + 25 = 90).
        assert_eq!(r.reassemble_at(chunk(3, 0, 2, &"c".repeat(25)), now), None);
        assert!(!r.partials.contains_key(&1));
        assert!(r.total_bytes <= 96);
        assert_eq!(
            r.reassemble_at(chunk(3, 1, 2, &"d".repeat(25)), now),
            Some(format!("{}{}", "c".repeat(25), "d".repeat(25)))
        );
        assert_eq!(r.partials.len(), 1);
        assert_eq!(r.total_bytes, 40);

        // Global budget (96 bytes) evicts oldest other partial (id=2, 40 bytes) when id=4 needs 60 bytes.
        assert_eq!(r.reassemble_at(chunk(4, 0, 2, &"e".repeat(60)), now), None);
        assert!(!r.partials.contains_key(&2));
        assert_eq!(r.total_bytes, 60);

        // TTL expiration purges stale partial id=4 and reclaims all bytes.
        let later = now + Duration::from_secs(11);
        assert_eq!(
            r.reassemble_at(chunk(5, 0, 1, "fresh"), later),
            Some("fresh".to_string())
        );
        assert!(r.partials.is_empty());
        assert_eq!(r.total_bytes, 0);
    }

    #[test]
    fn split_for_datachannel_rejects_oversized_and_respects_max_chunks() {
        let next_id = AtomicU64::new(1);
        let oversized = "x".repeat(DC_MAX_MESSAGE_BYTES + 1);
        assert!(split_for_datachannel(oversized, &next_id).is_err());

        let exact_max = "x".repeat(DC_MAX_MESSAGE_BYTES);
        let frames = split_for_datachannel(exact_max, &next_id).unwrap();
        assert_eq!(frames.len(), DC_MAX_CHUNKS);
    }

    #[tokio::test]
    async fn connect_rendezvous_enforces_timeout_and_message_size_limit() -> Result<()> {
        // 1. Stalled TCP server hits connect timeout promptly.
        let stalled_listener = TcpListener::bind("127.0.0.1:0").await?;
        let stalled_addr = stalled_listener.local_addr()?;
        let _stalled = tokio::spawn(async move {
            let (_stream, _) = stalled_listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let started = tokio::time::Instant::now();
        let err = connect_rendezvous(
            &format!("ws://{stalled_addr}/p2p"),
            Duration::from_millis(120),
        )
        .await;
        assert!(err.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));

        // 2. Oversized server frame (> MAX_WS_MESSAGE_BYTES) is rejected by ws_config.
        let big_listener = TcpListener::bind("127.0.0.1:0").await?;
        let big_addr = big_listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (stream, _) = big_listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws
                .send(Message::Text("z".repeat(MAX_WS_MESSAGE_BYTES + 1024)))
                .await;
            let _ = ws.next().await;
        });
        let mut ws = connect_rendezvous(&format!("ws://{big_addr}/p2p"), Duration::from_secs(2))
            .await?;
        let next = ws.next().await;
        assert!(matches!(next, Some(Err(_))));
        drop(ws);
        let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
        Ok(())
    }

    #[tokio::test]
    async fn control_loop_keepalive_idle_timeout_and_exponential_backoff_reset() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("ws://{}/p2p", listener.local_addr()?);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let saw_ping = Arc::new(AtomicBool::new(false));
        let saw_ping_server = saw_ping.clone();
        let shutdown_trigger = shutdown_tx.clone();
        let attempt_times = Arc::new(tokio::sync::Mutex::new(Vec::<tokio::time::Instant>::new()));
        let attempt_times_server = attempt_times.clone();

        let mock_server = tokio::spawn(async move {
            for attempt in 1..=5 {
                let (stream, _) = listener.accept().await.unwrap();
                attempt_times_server
                    .lock()
                    .await
                    .push(tokio::time::Instant::now());
                let mut ws = accept_async(stream).await.unwrap();
                match attempt {
                    1..=3 => {
                        // Fail before registration to exercise exponential backoff.
                        let _ = ws.close(None).await;
                    }
                    4 => {
                        // Complete registration, wait for Ping, do NOT reply Pong so client times out.
                        let _ = read_control_ws(&mut ws).await.unwrap();
                        write_control_ws(
                            &mut ws,
                            &Control::ServerRegistered {
                                session: "sess".into(),
                            },
                        )
                        .await
                        .unwrap();
                        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
                        while tokio::time::Instant::now() < deadline {
                            match tokio::time::timeout(Duration::from_millis(250), ws.next()).await
                            {
                                Ok(Some(Ok(Message::Ping(_)))) => {
                                    saw_ping_server.store(true, Ordering::SeqCst);
                                    // Stop reading so tungstenite will not auto-send Pong.
                                    tokio::time::sleep(Duration::from_millis(250)).await;
                                    break;
                                }
                                Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => {
                                    break
                                }
                                _ => {}
                            }
                        }
                    }
                    5 => {
                        // Reconnected after registration; stop task cleanly via shutdown signal.
                        let _ = read_control_ws(&mut ws).await;
                        let _ = shutdown_trigger.send(true);
                        let _ = ws.next().await;
                    }
                    _ => unreachable!(),
                }
            }
        });

        let config = TransportConfig {
            ws_connect_timeout: Duration::from_secs(2),
            control_ping_interval: Duration::from_millis(40),
            control_idle_timeout: Duration::from_millis(120),
            reconnect_initial_backoff: Duration::from_millis(40),
            reconnect_max_backoff: Duration::from_millis(120),
            max_concurrent_peers: 4,
            peer_shutdown_grace: Duration::from_secs(1),
            webrtc_handshake_timeout: Duration::from_secs(5),
        };
        let handler: ConnectionHandler = Arc::new(|_in_rx, _out_tx| Box::pin(async {}));

        tokio::time::timeout(
            Duration::from_secs(5),
            run_server_registration_with_config(
                url,
                "token".into(),
                handler,
                shutdown_rx,
                config,
            ),
        )
        .await
        .expect("registration loop should exit on shutdown");
        mock_server.await?;

        assert!(
            saw_ping.load(Ordering::SeqCst),
            "control loop should send periodic Ping"
        );
        let times = attempt_times.lock().await;
        assert_eq!(times.len(), 5);
        let gap12 = times[1].duration_since(times[0]);
        let gap23 = times[2].duration_since(times[1]);
        let gap34 = times[3].duration_since(times[2]);
        assert!(
            gap23 >= gap12,
            "second failure backoff ({gap23:?}) should grow from first ({gap12:?})"
        );
        assert!(
            gap34 >= Duration::from_millis(100),
            "third failure backoff ({gap34:?}) should reach capped backoff"
        );
        Ok(())
    }

    #[tokio::test]
    async fn webrtc_enforces_single_datachannel_peer_limit_and_shutdown_cascade() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("ws://{}/p2p", listener.local_addr()?);
            let token = "test-device-token";
            let (session, secret) = derive_credentials(token);

            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let handler_calls = Arc::new(AtomicUsize::new(0));
            let handler_exited = Arc::new(Notify::new());
            let handler_calls_cb = handler_calls.clone();
            let handler_exited_cb = handler_exited.clone();

            let handler: ConnectionHandler = Arc::new(move |mut in_rx, out_tx| {
                let calls = handler_calls_cb.clone();
                let exited = handler_exited_cb.clone();
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    while let Some(msg) = in_rx.recv().await {
                        if out_tx.send(format!("echo:{msg}")).await.is_err() {
                            break;
                        }
                    }
                    exited.notify_one();
                })
            });

            let config = TransportConfig {
                max_concurrent_peers: 1,
                peer_shutdown_grace: Duration::from_secs(2),
                webrtc_handshake_timeout: Duration::from_secs(8),
                ..Default::default()
            };
            let reg_task = tokio::spawn(run_server_registration_with_config(
                url,
                token.into(),
                handler,
                shutdown_rx,
                config,
            ));

            // Accept control registration from transport.
            let (ctrl_stream, _) = listener.accept().await?;
            let mut ctrl_ws = accept_async(ctrl_stream).await?;
            assert!(matches!(
                read_control_ws(&mut ctrl_ws).await?,
                Control::RegisterServer { .. }
            ));
            write_control_ws(
                &mut ctrl_ws,
                &Control::ServerRegistered {
                    session: session.clone(),
                },
            )
            .await?;

            // Create local client RTCPeerConnection with primary "polaris" DC.
            let api = APIBuilder::new().build();
            let client_pc = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await?);
            let dc1 = client_pc.create_data_channel("polaris", None).await?;
            let dc1_open = Arc::new(Notify::new());
            let dc1_open_cb = dc1_open.clone();
            dc1.on_open(Box::new(move || {
                dc1_open_cb.notify_one();
                Box::pin(async {})
            }));
            let (reply_tx, mut reply_rx) = mpsc::channel::<String>(4);
            dc1.on_message(Box::new(move |msg: DataChannelMessage| {
                let tx = reply_tx.clone();
                Box::pin(async move {
                    if let Ok(text) = String::from_utf8(msg.data.to_vec()) {
                        let _ = tx.send(text).await;
                    }
                })
            }));

            let (client_ice_tx, mut client_ice_rx) = mpsc::channel::<serde_json::Value>(32);
            client_pc.on_ice_candidate(Box::new(move |cand| {
                let tx = client_ice_tx.clone();
                Box::pin(async move {
                    if let Some(cand) = cand {
                        if let Ok(json) = cand.to_json() {
                            if let Ok(val) = serde_json::to_value(json) {
                                let _ = tx.send(val).await;
                            }
                        }
                    }
                })
            }));

            let offer = client_pc.create_offer(None).await?;
            client_pc.set_local_description(offer.clone()).await?;

            // Deliver IncomingWebRtc to transport and accept its signaling connection.
            write_control_ws(
                &mut ctrl_ws,
                &Control::IncomingWebRtc {
                    session: session.clone(),
                    signal_id: "sig-1".into(),
                    sdp: offer.sdp,
                },
            )
            .await?;

            let (sig_stream, _) = listener.accept().await?;
            let mut sig_ws = accept_async(sig_stream).await?;
            assert!(matches!(
                read_control_ws(&mut sig_ws).await?,
                Control::AcceptWebRtc { .. }
            ));

            let Control::WebRtcAnswer { sdp: answer_sdp } = read_control_ws(&mut sig_ws).await?
            else {
                anyhow::bail!("expected WebRtcAnswer");
            };
            client_pc
                .set_remote_description(RTCSessionDescription::answer(answer_sdp)?)
                .await?;

            // Relay ICE candidates until dc1 opens.
            let client_pc_ice = client_pc.clone();
            let ice_bridge = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        Some(cand) = client_ice_rx.recv() => {
                            let _ = write_control_ws(&mut sig_ws, &Control::WebRtcCandidate { candidate: cand }).await;
                        }
                        msg = sig_ws.next() => {
                            match msg {
                                Some(Ok(Message::Text(text))) => {
                                    if let Ok(Control::WebRtcCandidate { candidate }) = serde_json::from_str::<Control>(&text) {
                                        if let Ok(init) = serde_json::from_value::<RTCIceCandidateInit>(candidate) {
                                            let _ = client_pc_ice.add_ice_candidate(init).await;
                                        }
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                _ => {}
                            }
                        }
                    }
                }
            });

            dc1_open.notified().await;
            ice_bridge.abort();

            // Verify primary DataChannel works.
            dc1.send_text("ping".to_string()).await?;
            assert_eq!(reply_rx.recv().await.as_deref(), Some("echo:ping"));
            assert_eq!(handler_calls.load(Ordering::SeqCst), 1);

            // Opening a duplicate "polaris" DataChannel on the same PeerConnection must be rejected & closed.
            let dc_dup = client_pc.create_data_channel("polaris", None).await?;
            let dup_closed = Arc::new(Notify::new());
            let dup_closed_cb = dup_closed.clone();
            dc_dup.on_close(Box::new(move || {
                dup_closed_cb.notify_one();
                Box::pin(async {})
            }));
            if dc_dup.ready_state()
                != webrtc::data_channel::data_channel_state::RTCDataChannelState::Closed
            {
                tokio::time::timeout(Duration::from_secs(2), dup_closed.notified())
                    .await
                    .expect("duplicate polaris data channel should be closed");
            }
            assert_eq!(
                handler_calls.load(Ordering::SeqCst),
                1,
                "duplicate data channel must not spawn a second connection handler"
            );

            // While 1 peer is active (max_concurrent_peers = 1), a second IncomingWebRtc must be rejected.
            write_control_ws(
                &mut ctrl_ws,
                &Control::IncomingWebRtc {
                    session,
                    signal_id: "sig-2".into(),
                    sdp: "v=0\r\n".into(),
                },
            )
            .await?;
            let second_accept = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
            assert!(
                second_accept.is_err(),
                "second offer beyond max_concurrent_peers must not open signaling connection"
            );
            let _ = secret;

            // Trigger shutdown: both registration task AND active PeerConnection / handler must exit promptly.
            let _ = shutdown_tx.send(true);
            tokio::time::timeout(Duration::from_secs(3), reg_task)
                .await
                .expect("registration task should exit promptly on shutdown")?;

            let _ = client_pc.close().await;
            anyhow::Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn handle_connection_exit_closes_datachannel_and_signals_done() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10), async {
            let api = APIBuilder::new().build();
            let pc_a = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await?);
            let pc_b = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await?);

            let (ice_a_tx, mut ice_a_rx) = mpsc::channel::<RTCIceCandidateInit>(16);
            pc_a.on_ice_candidate(Box::new(move |cand| {
                let tx = ice_a_tx.clone();
                Box::pin(async move {
                    if let Some(cand) = cand {
                        if let Ok(json) = cand.to_json() {
                            let _ = tx.send(json).await;
                        }
                    }
                })
            }));
            let (ice_b_tx, mut ice_b_rx) = mpsc::channel::<RTCIceCandidateInit>(16);
            pc_b.on_ice_candidate(Box::new(move |cand| {
                let tx = ice_b_tx.clone();
                Box::pin(async move {
                    if let Some(cand) = cand {
                        if let Ok(json) = cand.to_json() {
                            let _ = tx.send(json).await;
                        }
                    }
                })
            }));

            let dc_a = pc_a.create_data_channel("polaris", None).await?;
            let dc_a_closed = Arc::new(Notify::new());
            let dc_a_closed_cb = dc_a_closed.clone();
            dc_a.on_close(Box::new(move || {
                dc_a_closed_cb.notify_one();
                Box::pin(async {})
            }));

            let (done_tx, mut done_rx) = mpsc::channel::<()>(1);
            let (_shutdown_tx, shutdown_rx) = watch::channel(false);
            let handler: ConnectionHandler = Arc::new(|_in_rx, _out_tx| {
                Box::pin(async {
                    // Return immediately to verify DataChannel close + done_tx signaling.
                })
            });

            pc_b.on_data_channel(Box::new(move |dc_b| {
                let handler = handler.clone();
                let done_tx = done_tx.clone();
                let shutdown_rx = shutdown_rx.clone();
                Box::pin(async move {
                    tokio::spawn(run_data_channel_connection(
                        dc_b,
                        handler,
                        done_tx,
                        shutdown_rx,
                    ));
                })
            }));

            let offer = pc_a.create_offer(None).await?;
            pc_a.set_local_description(offer.clone()).await?;
            pc_b.set_remote_description(offer).await?;
            let answer = pc_b.create_answer(None).await?;
            pc_b.set_local_description(answer.clone()).await?;
            pc_a.set_remote_description(answer).await?;

            let pc_a_ice = pc_a.clone();
            let pc_b_ice = pc_b.clone();
            let pump = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        Some(c) = ice_a_rx.recv() => { let _ = pc_b_ice.add_ice_candidate(c).await; }
                        Some(c) = ice_b_rx.recv() => { let _ = pc_a_ice.add_ice_candidate(c).await; }
                        else => break,
                    }
                }
            });

            tokio::time::timeout(Duration::from_secs(5), done_rx.recv())
                .await
                .expect("done_tx should fire when handle_connection exits");
            tokio::time::timeout(Duration::from_secs(5), dc_a_closed.notified())
                .await
                .expect("remote data channel should close when handle_connection exits");

            pump.abort();
            let _ = pc_a.close().await;
            let _ = pc_b.close().await;
            anyhow::Ok(())
        })
        .await?
    }
}
