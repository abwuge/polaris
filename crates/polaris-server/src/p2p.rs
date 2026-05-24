use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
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

use polaris_server::app::AppState;
use polaris_server::ws::{handle_text_connection, InboundText};

type RootWs = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

pub const DEFAULT_P2P_ROOT: &str = "polaris.hxwu.top";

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
    IncomingTunnel {
        tunnel_id: u64,
    },
    #[serde(rename = "incoming_webrtc")]
    IncomingWebRtc {
        session: String,
        signal_id: u64,
        sdp: String,
    },
    #[serde(rename = "accept_webrtc")]
    AcceptWebRtc {
        session: String,
        secret: String,
        signal_id: u64,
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

pub fn local_ws_target(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V4(ip) if ip == Ipv4Addr::UNSPECIFIED => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port())
        }
        IpAddr::V6(ip) if ip == Ipv6Addr::UNSPECIFIED => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), addr.port())
        }
        _ => addr,
    }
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
    session: String,
    secret: String,
    target: SocketAddr,
    state: AppState,
) {
    install_rustls_provider();
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    loop {
        match server_control_loop(&rendezvous, &session, &secret, target, state.clone()).await {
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
    _target: SocketAddr,
    state: AppState,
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
            info!("p2p registered session={session}; root={rendezvous}");
        }
        Control::Error { message } => anyhow::bail!("{message}"),
        other => anyhow::bail!("unexpected p2p registration response: {other:?}"),
    }

    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(text) => match serde_json::from_str::<Control>(&text)? {
                Control::IncomingTunnel { tunnel_id } => {
                    warn!("ignoring legacy p2p relay tunnel {tunnel_id}");
                }
                Control::IncomingWebRtc {
                    session,
                    signal_id,
                    sdp,
                } => {
                    let rendezvous = rendezvous.to_string();
                    let secret = secret.to_string();
                    let state = state.clone();
                    tokio::spawn(async move {
                        if let Err(e) =
                            accept_webrtc_offer(rendezvous, session, secret, signal_id, sdp, state)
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
    signal_id: u64,
    offer_sdp: String,
    state: AppState,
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
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel::<Control>();
    tokio::spawn(async move {
        while let Some(frame) = signal_rx.recv().await {
            let text = match serde_json::to_string(&frame) {
                Ok(text) => text,
                Err(e) => {
                    warn!("encoding webrtc signal failed: {e}");
                    continue;
                }
            };
            if signal_sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = signal_sink.close().await;
    });

    let (ice_tx, mut ice_rx) = mpsc::unbounded_channel::<Control>();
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
            let _ = signal_tx.send(Control::WebRtcCandidate { candidate });
        })
    }));

    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<()>();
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
                let _ = done_tx.send(());
            }
        })
    }));

    let state_for_dc = state.clone();
    let done_for_dc = done_tx.clone();
    pc.on_data_channel(Box::new(move |dc| {
        let state = state_for_dc.clone();
        let done_tx = done_for_dc.clone();
        Box::pin(async move {
            if dc.label() == "polaris" {
                tokio::spawn(run_data_channel_connection(dc, state, done_tx));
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
        .map_err(|_| anyhow::anyhow!("webrtc signaling closed before answer"))?;
    signal_tx
        .send(Control::WebRtcComplete {
            status: "answer_sent".into(),
        })
        .ok();

    let signal_for_ice = signal_tx.clone();
    tokio::spawn(async move {
        while let Some(candidate) = ice_rx.recv().await {
            if signal_for_ice.send(candidate).is_err() {
                break;
            }
        }
    });

    let pc_for_signal = pc.clone();
    tokio::spawn(async move {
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
    let _ = done_rx.recv().await;
    let _ = pc.close().await;
    Ok(())
}

async fn run_data_channel_connection(
    dc: Arc<RTCDataChannel>,
    state: AppState,
    done_tx: mpsc::UnboundedSender<()>,
) {
    let (in_tx, in_rx) = mpsc::unbounded_channel::<InboundText>();
    let (raw_out_tx, mut raw_out_rx) = mpsc::unbounded_channel::<String>();

    let in_tx_message = in_tx.clone();
    dc.on_message(Box::new(move |msg: DataChannelMessage| {
        let in_tx = in_tx_message.clone();
        Box::pin(async move {
            if !msg.is_string {
                return;
            }
            let Ok(text) = String::from_utf8(msg.data.to_vec()) else {
                return;
            };
            let _ = in_tx.send(InboundText::Text(text));
        })
    }));

    let in_tx_close = in_tx.clone();
    let done_tx_close = done_tx.clone();
    dc.on_close(Box::new(move || {
        let in_tx = in_tx_close.clone();
        let done_tx = done_tx_close.clone();
        Box::pin(async move {
            let _ = in_tx.send(InboundText::Close);
            let _ = done_tx.send(());
        })
    }));

    let dc_writer = dc.clone();
    tokio::spawn(async move {
        while let Some(text) = raw_out_rx.recv().await {
            if dc_writer.send_text(text).await.is_err() {
                break;
            }
        }
        let _ = dc_writer.close().await;
    });

    handle_text_connection(in_rx, raw_out_tx, state, "webrtc").await;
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
    ws.send(Message::Text(serde_json::to_string(frame)?.into()))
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
