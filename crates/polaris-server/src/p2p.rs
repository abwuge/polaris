use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};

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
        session: String,
        tunnel_id: u64,
        mode: TunnelMode,
    },
    AcceptTunnel {
        session: String,
        secret: String,
        tunnel_id: u64,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TunnelMode {
    Tcp,
    PolarisWs,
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
) {
    install_rustls_provider();
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    loop {
        match server_control_loop(&rendezvous, &session, &secret, target).await {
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
    target: SocketAddr,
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
            info!("p2p registered session={session}; target={target}; root={rendezvous}");
        }
        Control::Error { message } => anyhow::bail!("{message}"),
        other => anyhow::bail!("unexpected p2p registration response: {other:?}"),
    }

    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(text) => match serde_json::from_str::<Control>(&text)? {
                Control::IncomingTunnel {
                    tunnel_id, mode, ..
                } => match mode {
                    TunnelMode::PolarisWs => {
                        let rendezvous = rendezvous.to_string();
                        let session = session.to_string();
                        let secret = secret.to_string();
                        tokio::spawn(async move {
                            if let Err(e) = accept_polaris_ws_tunnel(
                                rendezvous, session, secret, tunnel_id, target,
                            )
                            .await
                            {
                                warn!("accepting p2p tunnel {tunnel_id} failed: {e:#}");
                            }
                        });
                    }
                    TunnelMode::Tcp => {
                        warn!("ignoring unsupported p2p TCP tunnel {tunnel_id}");
                    }
                },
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

async fn accept_polaris_ws_tunnel(
    rendezvous: String,
    session: String,
    secret: String,
    tunnel_id: u64,
    target: SocketAddr,
) -> Result<()> {
    let target_url = format!("ws://{target}/ws");
    let (local, _) = connect_async(&target_url)
        .await
        .with_context(|| format!("connecting local polaris-server websocket {target_url}"))?;
    let mut remote = connect_rendezvous(&rendezvous).await?;
    write_control_ws(
        &mut remote,
        &Control::AcceptTunnel {
            session,
            secret,
            tunnel_id,
        },
    )
    .await?;
    info!("accepted p2p direct websocket tunnel {tunnel_id}");
    relay_websockets(remote, local).await?;
    info!("p2p direct websocket tunnel {tunnel_id} closed");
    Ok(())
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

fn is_local_rendezvous(input: &str) -> bool {
    input.starts_with("127.")
        || input.starts_with("localhost")
        || input.starts_with("[::1]")
        || input.starts_with("::1")
}

fn install_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
