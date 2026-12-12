use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{future::BoxFuture, SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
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

const WEBRTC_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);
const DC_CHUNK_CHARS: usize = 4096;
const DC_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const DC_MAX_PARTIALS: usize = 32;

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
    let url = if input.starts_with("ws://") || input.starts_with("wss://") {
        input.to_string()
    } else if is_local_rendezvous(input) {
        format!("ws://{input}")
    } else {
        format!("wss://{input}")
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

pub async fn run_server_registration(
    rendezvous: String,
    device_token: String,
    handle_connection: ConnectionHandler,
) {
    install_rustls_provider();
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    let (session, secret) = derive_credentials(&device_token);
    loop {
        match server_control_loop(&rendezvous, &session, &secret, handle_connection.clone()).await {
            Ok(()) => warn!("p2p registration ended; reconnecting"),
            Err(e) => warn!("p2p registration failed: {e:#}; reconnecting"),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn server_control_loop(
    rendezvous: &str,
    session: &str,
    secret: &str,
    handle_connection: ConnectionHandler,
) -> Result<()> {
    let mut ws = connect_rendezvous(rendezvous).await?;
    write_control_ws(
        &mut ws,
        &Control::RegisterServer {
            session: session.to_string(),
            secret: secret.to_string(),
        },
    )
    .await?;

    match read_control_ws(&mut ws).await? {
        Control::ServerRegistered { session } => {
            info!(
                "p2p registered session={}..; root={rendezvous}",
                session_tag(&session)
            );
        }
        Control::Error { message } => anyhow::bail!("{message}"),
        other => anyhow::bail!("unexpected p2p registration response: {other:?}"),
    }

    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(text) => match serde_json::from_str::<Control>(&text)? {
                Control::IncomingWebRtc {
                    session,
                    signal_id,
                    sdp,
                } => {
                    let rendezvous = rendezvous.to_string();
                    let secret = secret.to_string();
                    let handle_connection = handle_connection.clone();
                    tokio::spawn(async move {
                        if let Err(e) = accept_webrtc_offer(
                            rendezvous,
                            session,
                            secret,
                            signal_id,
                            sdp,
                            handle_connection,
                        )
                        .await
                        {
                            warn!("accepting webrtc direct connection failed: {e:#}");
                        }
                    });
                }
                Control::Error { message } => anyhow::bail!("p2p root error: {message}"),
                other => warn!("ignoring p2p control frame: {other:?}"),
            },
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => {}
            other => warn!("ignoring non-control p2p frame: {other:?}"),
        }
    }

    Ok(())
}

async fn accept_webrtc_offer(
    rendezvous: String,
    session: String,
    secret: String,
    signal_id: String,
    offer_sdp: String,
    handle_connection: ConnectionHandler,
) -> Result<()> {
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    let mut signal_ws = connect_rendezvous(&rendezvous).await?;

    write_control_ws(
        &mut signal_ws,
        &Control::AcceptWebRtc {
            session,
            secret,
            signal_id,
        },
    )
    .await?;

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
    pc.on_data_channel(Box::new(move |dc| {
        let handle_connection = handler_for_dc.clone();
        let done_tx = done_for_dc.clone();
        let connected = connected_for_dc.clone();
        Box::pin(async move {
            if dc.label() == "polaris" {
                connected.notify_one();
                tokio::spawn(run_data_channel_connection(dc, handle_connection, done_tx));
            }
        })
    }));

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
        _ = tokio::time::sleep(WEBRTC_HANDSHAKE_TIMEOUT) => {
            warn!("webrtc handshake timed out waiting for data channel");
            false
        }
    };

    drop(signal_tx);
    ice_pump.abort();
    signal_reader.abort();
    let _ = signal_writer.await;

    if opened {
        let _ = done_rx.recv().await;
    }
    let _ = pc.close().await;
    Ok(())
}

async fn run_data_channel_connection(
    dc: Arc<RTCDataChannel>,
    handle_connection: ConnectionHandler,
    done_tx: mpsc::Sender<()>,
) {
    let (in_tx, in_rx) = mpsc::channel::<String>(1);
    let incoming = Arc::new(StdMutex::new(Some(in_tx)));
    let (raw_out_tx, mut raw_out_rx) = mpsc::channel::<String>(1);
    let partials = Arc::new(StdMutex::new(HashMap::<u64, PartialChunks>::new()));

    let incoming_message = incoming.clone();
    let partials_in = partials.clone();
    dc.on_message(Box::new(move |msg: DataChannelMessage| {
        let incoming = incoming_message.clone();
        let partials = partials_in.clone();
        Box::pin(async move {
            if !msg.is_string {
                return;
            }
            let Ok(text) = String::from_utf8(msg.data.to_vec()) else {
                return;
            };
            if let Some(full) = reassemble_chunk(&partials, text) {
                let sender = incoming.lock().unwrap().clone();
                if let Some(sender) = sender {
                    let _ = sender.send(full).await;
                }
            }
        })
    }));

    let done_tx_close = done_tx.clone();
    dc.on_close(Box::new(move || {
        let incoming = incoming.clone();
        let done_tx = done_tx_close.clone();
        Box::pin(async move {
            incoming.lock().unwrap().take();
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
    tokio::spawn(async move {
        'writer: while let Some(text) = raw_out_rx.recv().await {
            for frame in split_for_datachannel(text, &next_chunk_id) {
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

    handle_connection(in_rx, raw_out_tx).await;
}

fn split_for_datachannel(text: String, next_id: &AtomicU64) -> impl Iterator<Item = String> {
    let chunked = text.len() > 16_384;
    let total = if chunked {
        text.chars().count().div_ceil(DC_CHUNK_CHARS)
    } else {
        1
    };
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let mut text = text;
    let mut offset = 0;
    (0..total).map(move |index| {
        if !chunked {
            return std::mem::take(&mut text);
        }
        let part: String = text[offset..].chars().take(DC_CHUNK_CHARS).collect();
        offset += part.len();
        serde_json::to_string(&DataChunk {
            polaris_chunk: id,
            index,
            total,
            data: part,
        })
        .expect("data channel chunks contain only strings and integers")
    })
}

fn reassemble_chunk(
    partials: &StdMutex<HashMap<u64, PartialChunks>>,
    text: String,
) -> Option<String> {
    if !text.starts_with("{\"polaris_chunk\":") {
        return Some(text);
    }
    let Ok(chunk) = serde_json::from_str::<DataChunk>(&text) else {
        return Some(text);
    };
    if chunk.total == 0 || chunk.index >= chunk.total || chunk.total > 4096 {
        return None;
    }
    let mut map = partials.lock().ok()?;
    if !map.contains_key(&chunk.polaris_chunk) && map.len() >= DC_MAX_PARTIALS {
        return None;
    }
    let entry = map
        .entry(chunk.polaris_chunk)
        .or_insert_with(|| PartialChunks {
            parts: vec![None; chunk.total],
            received: 0,
            bytes: 0,
        });
    if entry.parts.len() != chunk.total {
        map.remove(&chunk.polaris_chunk);
        return None;
    }
    if entry.parts[chunk.index].is_none() {
        entry.bytes += chunk.data.len();
        if entry.bytes > DC_MAX_MESSAGE_BYTES {
            map.remove(&chunk.polaris_chunk);
            return None;
        }
        entry.parts[chunk.index] = Some(chunk.data);
        entry.received += 1;
    }
    if entry.received == chunk.total {
        let complete = map.remove(&chunk.polaris_chunk)?;
        let mut out = String::with_capacity(complete.bytes);
        for part in complete.parts {
            out.push_str(&part?);
        }
        return Some(out);
    }
    None
}

async fn connect_rendezvous(url: &str) -> Result<RootWs> {
    let (ws, _) = connect_async(url)
        .await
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
    input.starts_with("127.")
        || input.starts_with("localhost")
        || input.starts_with("[::1]")
        || input.starts_with("::1")
}

fn install_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_preserve_multibyte_frames_and_deliver_exactly_once() {
        let next_id = AtomicU64::new(1);
        let partials = StdMutex::new(HashMap::new());
        for text in ["hello".to_owned(), "abc😀记忆".repeat(5000)] {
            let result: Vec<_> = split_for_datachannel(text.clone(), &next_id)
                .filter_map(|frame| reassemble_chunk(&partials, frame))
                .collect();
            assert_eq!(result, vec![text]);
            assert!(partials.lock().unwrap().is_empty());
        }
    }
}
