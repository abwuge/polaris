use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use polaris_protocol::{Command as PolarisCommand, Frame, ServerEvent};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_async, connect_async, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

type RootWs = WebSocketStream<TcpStream>;
type SidecarWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

const DEFAULT_ROOT_RENDEZVOUS: &str = "polaris.hxwu.top";

#[derive(Parser, Debug)]
#[command(name = "polaris-p2p", about = "Polaris P2P rendezvous/tunnel sidecar")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Public WSS rendezvous endpoint used to pair client and server sidecars.
    Rendezvous {
        /// Address to bind behind Caddy.
        #[arg(long, default_value = "127.0.0.1:7777")]
        bind: SocketAddr,
    },

    /// Run beside polaris-server and expose it through the rendezvous.
    Server {
        /// Rendezvous URL or host, e.g. wss://polaris.hxwu.top/p2p.
        #[arg(long, default_value = DEFAULT_ROOT_RENDEZVOUS)]
        rendezvous: String,
        /// Shared rendezvous session name.
        #[arg(long)]
        session: String,
        /// Shared secret for this session.
        #[arg(long)]
        secret: String,
        /// Local polaris-server endpoint to tunnel to.
        #[arg(long)]
        target: SocketAddr,
    },

    /// Run beside a Polaris client and expose a local tunnel endpoint.
    Client {
        /// Rendezvous URL or host, e.g. wss://polaris.hxwu.top/p2p.
        #[arg(long, default_value = DEFAULT_ROOT_RENDEZVOUS)]
        rendezvous: String,
        /// Shared rendezvous session name.
        #[arg(long)]
        session: String,
        /// Shared secret for this session.
        #[arg(long)]
        secret: String,
        /// Local address for the client/UI to connect to.
        #[arg(long, default_value = "127.0.0.1:0")]
        listen: SocketAddr,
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
    OpenTunnel {
        session: String,
        secret: String,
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

#[derive(Clone)]
struct ServerHandle {
    secret: String,
    tx: mpsc::UnboundedSender<Control>,
}

enum PendingTunnel {
    Tcp(RootWs),
    PolarisWs {
        ws: RootWs,
        first_message: Message,
        first_seq: u64,
    },
}

#[derive(Default)]
struct RendezvousState {
    servers: Mutex<HashMap<String, ServerHandle>>,
    pending: Mutex<HashMap<u64, PendingTunnel>>,
    next_tunnel_id: AtomicU64,
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();

    match Args::parse().command {
        Command::Rendezvous { bind } => run_rendezvous(bind).await,
        Command::Server {
            rendezvous,
            session,
            secret,
            target,
        } => run_server_sidecar(rendezvous, session, secret, target).await,
        Command::Client {
            rendezvous,
            session,
            secret,
            listen,
        } => run_client_sidecar(rendezvous, session, secret, listen).await,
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

async fn handle_rendezvous_conn(
    state: Arc<RendezvousState>,
    stream: TcpStream,
    peer: SocketAddr,
) -> Result<()> {
    let mut ws = accept_async(stream)
        .await
        .with_context(|| format!("accepting websocket from {peer}"))?;
    let first_text = read_text_ws(&mut ws)
        .await
        .context("reading first websocket frame")?;

    let Ok(first) = serde_json::from_str::<Control>(&first_text) else {
        return handle_direct_polaris_ws(state, ws, peer, first_text).await;
    };

    match first {
        Control::RegisterServer { session, secret } => {
            let (tx, mut rx) = mpsc::unbounded_channel::<Control>();
            {
                let mut servers = state.servers.lock().await;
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
            info!("server sidecar registered session={session} from {peer}");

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
            info!("server sidecar unregistered session={session}");
            Ok(())
        }
        Control::OpenTunnel { session, secret } => {
            let handle = {
                let servers = state.servers.lock().await;
                servers.get(&session).cloned()
            };
            let Some(handle) = handle else {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "server sidecar is not registered".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            };
            if handle.secret != secret {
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

            let tunnel_id = state.next_tunnel_id.fetch_add(1, Ordering::Relaxed) + 1;
            state
                .pending
                .lock()
                .await
                .insert(tunnel_id, PendingTunnel::Tcp(ws));
            if handle
                .tx
                .send(Control::IncomingTunnel {
                    session: session.clone(),
                    tunnel_id,
                    mode: TunnelMode::Tcp,
                })
                .is_err()
            {
                let mut pending = state.pending.lock().await;
                if let Some(pending) = pending.remove(&tunnel_id) {
                    reject_pending_tunnel(pending, "server sidecar disconnected")
                        .await
                        .ok();
                }
                return Ok(());
            }

            let state2 = state.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let stale = state2.pending.lock().await.remove(&tunnel_id);
                if let Some(pending) = stale {
                    warn!("tunnel {tunnel_id} timed out waiting for server accept");
                    reject_pending_tunnel(pending, "server sidecar accept timed out")
                        .await
                        .ok();
                }
            });
            Ok(())
        }
        Control::AcceptTunnel {
            session,
            secret,
            tunnel_id,
        } => {
            let valid = {
                let servers = state.servers.lock().await;
                servers
                    .get(&session)
                    .is_some_and(|handle| handle.secret == secret)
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

            let Some(pending) = state.pending.lock().await.remove(&tunnel_id) else {
                write_control_ws(
                    &mut ws,
                    &Control::Error {
                        message: "tunnel is not pending".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            };
            info!("paired p2p tunnel {tunnel_id} for session={session}");
            tokio::spawn(async move {
                let result = match pending {
                    PendingTunnel::Tcp(client_ws) => relay_websockets(client_ws, ws).await,
                    PendingTunnel::PolarisWs {
                        ws: client_ws,
                        first_message,
                        ..
                    } => relay_polaris_ws_tunnel(client_ws, ws, first_message).await,
                };
                match result {
                    Ok(()) => info!("tunnel {tunnel_id} closed"),
                    Err(e) => warn!("tunnel {tunnel_id} relay failed: {e:#}"),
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

async fn handle_direct_polaris_ws(
    state: Arc<RendezvousState>,
    mut ws: RootWs,
    peer: SocketAddr,
    first_text: String,
) -> Result<()> {
    let frame: Frame<PolarisCommand> = match serde_json::from_str(&first_text) {
        Ok(frame) => frame,
        Err(e) => {
            warn!("direct Polaris websocket from {peer} sent invalid first frame: {e}");
            return Ok(());
        }
    };
    let first_seq = frame.seq;
    let session = match frame.payload {
        PolarisCommand::Hello { token, .. } => token,
        _ => {
            write_polaris_rejection(&mut ws, Some(first_seq), "first frame must be Hello")
                .await
                .ok();
            return Ok(());
        }
    };

    let handle = {
        let servers = state.servers.lock().await;
        servers.get(&session).cloned()
    };
    let Some(handle) = handle else {
        write_polaris_rejection(&mut ws, Some(first_seq), "server is not registered")
            .await
            .ok();
        return Ok(());
    };

    let tunnel_id = state.next_tunnel_id.fetch_add(1, Ordering::Relaxed) + 1;
    state.pending.lock().await.insert(
        tunnel_id,
        PendingTunnel::PolarisWs {
            ws,
            first_message: Message::Text(first_text.into()),
            first_seq,
        },
    );
    if handle
        .tx
        .send(Control::IncomingTunnel {
            session: session.clone(),
            tunnel_id,
            mode: TunnelMode::PolarisWs,
        })
        .is_err()
    {
        let mut pending = state.pending.lock().await;
        if let Some(pending) = pending.remove(&tunnel_id) {
            reject_pending_tunnel(pending, "server sidecar disconnected")
                .await
                .ok();
        }
        return Ok(());
    }

    let state2 = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let stale = state2.pending.lock().await.remove(&tunnel_id);
        if let Some(pending) = stale {
            warn!("direct Polaris tunnel {tunnel_id} timed out waiting for server accept");
            reject_pending_tunnel(pending, "server sidecar accept timed out")
                .await
                .ok();
        }
    });
    Ok(())
}

async fn relay_polaris_ws_tunnel(
    client_ws: RootWs,
    mut server_ws: RootWs,
    first_message: Message,
) -> Result<()> {
    forward_ws_message(first_message, &mut server_ws).await?;
    relay_websockets(client_ws, server_ws).await
}

async fn reject_pending_tunnel(pending: PendingTunnel, message: &str) -> Result<()> {
    match pending {
        PendingTunnel::Tcp(mut ws) => {
            write_control_ws(
                &mut ws,
                &Control::Error {
                    message: message.to_string(),
                },
            )
            .await?;
        }
        PendingTunnel::PolarisWs {
            mut ws, first_seq, ..
        } => {
            write_polaris_rejection(&mut ws, Some(first_seq), message).await?;
        }
    }
    Ok(())
}

async fn run_server_sidecar(
    rendezvous: String,
    session: String,
    secret: String,
    target: SocketAddr,
) -> Result<()> {
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    loop {
        match server_control_loop(&rendezvous, &session, &secret, target).await {
            Ok(()) => warn!("server sidecar control connection ended; reconnecting"),
            Err(e) => warn!("server sidecar control failed: {e:#}; reconnecting"),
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
            info!("server sidecar registered session={session}; target={target}");
            println!("POLARIS_P2P_SERVER_READY session={session} target={target}");
        }
        Control::Error { message } => anyhow::bail!("{message}"),
        other => anyhow::bail!("unexpected registration response: {other:?}"),
    }

    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(text) => match serde_json::from_str::<Control>(&text)? {
                Control::IncomingTunnel {
                    tunnel_id, mode, ..
                } => {
                    let rendezvous = rendezvous.to_string();
                    let session = session.to_string();
                    let secret = secret.to_string();
                    tokio::spawn(async move {
                        let result = match mode {
                            TunnelMode::Tcp => {
                                accept_server_tunnel(
                                    rendezvous, session, secret, tunnel_id, target,
                                )
                                .await
                            }
                            TunnelMode::PolarisWs => {
                                accept_polaris_ws_tunnel(
                                    rendezvous, session, secret, tunnel_id, target,
                                )
                                .await
                            }
                        };
                        if let Err(e) = result {
                            warn!("accepting tunnel {tunnel_id} failed: {e:#}");
                        }
                    });
                }
                Control::Error { message } => {
                    anyhow::bail!("rendezvous error: {message}");
                }
                other => warn!("ignoring control frame: {other:?}"),
            },
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => {}
            other => warn!("ignoring non-control frame: {other:?}"),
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
    info!("server accepted direct Polaris websocket tunnel {tunnel_id}");
    relay_websockets(remote, local).await?;
    info!("server direct Polaris websocket tunnel {tunnel_id} closed");
    Ok(())
}

async fn accept_server_tunnel(
    rendezvous: String,
    session: String,
    secret: String,
    tunnel_id: u64,
    target: SocketAddr,
) -> Result<()> {
    let local = TcpStream::connect(target)
        .await
        .with_context(|| format!("connecting local polaris-server {target}"))?;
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
    info!("server accepted p2p tunnel {tunnel_id}");
    pump_tcp_websocket(local, remote).await?;
    info!("server tunnel {tunnel_id} closed");
    Ok(())
}

async fn run_client_sidecar(
    rendezvous: String,
    session: String,
    secret: String,
    listen: SocketAddr,
) -> Result<()> {
    let rendezvous = normalize_rendezvous_url(&rendezvous);
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding local client tunnel on {listen}"))?;
    let local = listener.local_addr()?;
    info!("client sidecar listening on {local}; rendezvous={rendezvous}");
    println!("POLARIS_P2P_CLIENT_READY listen={local}");
    println!("POLARIS_P2P_WS_URL ws://{local}/ws");
    serve_client_sidecar(listener, rendezvous, session, secret).await
}

async fn serve_client_sidecar(
    listener: TcpListener,
    rendezvous: String,
    session: String,
    secret: String,
) -> Result<()> {
    loop {
        let (inbound, peer) = listener.accept().await?;
        let rendezvous = rendezvous.clone();
        let session = session.clone();
        let secret = secret.clone();
        tokio::spawn(async move {
            if let Err(e) = open_client_tunnel(inbound, rendezvous, session, secret).await {
                warn!("local client connection {peer} failed: {e:#}");
            }
        });
    }
}

async fn open_client_tunnel(
    inbound: TcpStream,
    rendezvous: String,
    session: String,
    secret: String,
) -> Result<()> {
    let mut remote = connect_rendezvous(&rendezvous).await?;
    write_control_ws(&mut remote, &Control::OpenTunnel { session, secret }).await?;
    pump_tcp_websocket(inbound, remote).await?;
    Ok(())
}

async fn connect_rendezvous(url: &str) -> Result<SidecarWs> {
    let (ws, _) = connect_async(url)
        .await
        .with_context(|| format!("connecting rendezvous {url}"))?;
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
    ws.send(Message::Text(serde_json::to_string(frame)?.into()))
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
    ws.send(Message::Text(serde_json::to_string(&frame)?.into()))
        .await?;
    Ok(())
}

async fn pump_tcp_websocket<S>(tcp: TcpStream, ws: WebSocketStream<S>) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let (mut ws_write, mut ws_read) = ws.split();

    let tcp_to_ws = async {
        let mut buf = [0_u8; 16 * 1024];
        loop {
            let n = tcp_read.read(&mut buf).await?;
            if n == 0 {
                let _ = ws_write.send(Message::Close(None)).await;
                break;
            }
            ws_write.send(Message::Binary(buf[..n].to_vec())).await?;
        }
        anyhow::Ok(())
    };

    let ws_to_tcp = async {
        while let Some(msg) = ws_read.next().await {
            match msg? {
                Message::Binary(bytes) => tcp_write.write_all(&bytes).await?,
                Message::Text(text) => tcp_write.write_all(text.as_bytes()).await?,
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Frame(_) => {}
            }
        }
        let _ = tcp_write.shutdown().await;
        anyhow::Ok(())
    };

    tokio::select! {
        result = tcp_to_ws => result,
        result = ws_to_tcp => result,
    }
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

fn normalize_rendezvous_url(input: &str) -> String {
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

fn is_local_rendezvous(input: &str) -> bool {
    input.starts_with("127.")
        || input.starts_with("localhost")
        || input.starts_with("[::1]")
        || input.starts_with("::1")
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

    #[tokio::test]
    async fn relays_tcp_between_client_and_server_sidecars_over_websockets() -> Result<()> {
        let echo_listener = TcpListener::bind("127.0.0.1:0").await?;
        let echo_addr = echo_listener.local_addr()?;
        let echo = tokio::spawn(async move {
            let (mut stream, _) = echo_listener.accept().await?;
            let mut buf = [0_u8; 4];
            stream.read_exact(&mut buf).await?;
            stream.write_all(b"pong").await?;
            anyhow::Ok(())
        });

        let rendezvous_listener = TcpListener::bind("127.0.0.1:0").await?;
        let rendezvous_addr = rendezvous_listener.local_addr()?;
        let rendezvous = tokio::spawn(serve_rendezvous(rendezvous_listener));

        let session = "test-session".to_string();
        let secret = "test-secret".to_string();
        let rendezvous_url = normalize_rendezvous_url(&rendezvous_addr.to_string());
        let server_rendezvous = rendezvous_url.clone();
        let server_session = session.clone();
        let server_secret = secret.clone();
        let server = tokio::spawn(async move {
            server_control_loop(
                &server_rendezvous,
                &server_session,
                &server_secret,
                echo_addr,
            )
            .await
        });

        let client_listener = TcpListener::bind("127.0.0.1:0").await?;
        let client_addr = client_listener.local_addr()?;
        let client = tokio::spawn(serve_client_sidecar(
            client_listener,
            rendezvous_url,
            session,
            secret,
        ));

        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut stream = TcpStream::connect(client_addr).await?;
        stream.write_all(b"ping").await?;
        let mut buf = [0_u8; 4];
        stream.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"pong");

        echo.await??;
        server.abort();
        client.abort();
        rendezvous.abort();
        Ok(())
    }

    #[tokio::test]
    async fn routes_direct_polaris_websocket_clients_by_hello_token() -> Result<()> {
        let local_listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_addr = local_listener.local_addr()?;
        let local_server = tokio::spawn(async move {
            let (stream, _) = local_listener.accept().await?;
            let mut ws = accept_async(stream).await?;
            let Some(msg) = ws.next().await else {
                anyhow::bail!("missing hello");
            };
            let Message::Text(text) = msg? else {
                anyhow::bail!("expected hello text");
            };
            let frame: Frame<PolarisCommand> = serde_json::from_str(&text)?;
            match frame.payload {
                PolarisCommand::Hello { token, .. } => assert_eq!(token, "direct-token"),
                other => anyhow::bail!("expected hello, got {other:?}"),
            }
            ws.send(Message::Text("direct-ok".into())).await?;
            anyhow::Ok(())
        });

        let rendezvous_listener = TcpListener::bind("127.0.0.1:0").await?;
        let rendezvous_addr = rendezvous_listener.local_addr()?;
        let rendezvous = tokio::spawn(serve_rendezvous(rendezvous_listener));

        let rendezvous_url = normalize_rendezvous_url(&rendezvous_addr.to_string());
        let server_rendezvous = rendezvous_url.clone();
        let server = tokio::spawn(async move {
            server_control_loop(
                &server_rendezvous,
                "direct-token",
                "direct-token",
                local_addr,
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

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
            .send(Message::Text(serde_json::to_string(&hello)?.into()))
            .await?;
        let Some(msg) = client_ws.next().await else {
            anyhow::bail!("missing direct response");
        };
        let Message::Text(text) = msg? else {
            anyhow::bail!("expected direct response text");
        };
        assert_eq!(text, "direct-ok");

        local_server.await??;
        server.abort();
        rendezvous.abort();
        Ok(())
    }

    #[test]
    fn normalizes_production_rendezvous_to_wss() {
        assert_eq!(
            normalize_rendezvous_url("polaris.hxwu.top"),
            "wss://polaris.hxwu.top/p2p"
        );
        assert_eq!(
            normalize_rendezvous_url("127.0.0.1:7777"),
            "ws://127.0.0.1:7777/p2p"
        );
    }
}
