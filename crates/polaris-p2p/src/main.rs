use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "polaris-p2p", about = "Polaris P2P rendezvous/tunnel sidecar")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Public rendezvous endpoint used to pair client and server sidecars.
    Rendezvous {
        /// Address to bind on the public host.
        #[arg(long, default_value = "0.0.0.0:7777")]
        bind: SocketAddr,
    },

    /// Run beside polaris-server and expose it through the rendezvous.
    Server {
        /// Public rendezvous endpoint, e.g. p2p.example.com:7777.
        #[arg(long)]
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
        /// Public rendezvous endpoint, e.g. p2p.example.com:7777.
        #[arg(long)]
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

#[derive(Clone)]
struct ServerHandle {
    secret: String,
    tx: mpsc::UnboundedSender<Control>,
}

#[derive(Default)]
struct RendezvousState {
    servers: Mutex<HashMap<String, ServerHandle>>,
    pending: Mutex<HashMap<u64, TcpStream>>,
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
    println!("POLARIS_P2P_RENDEZVOUS {local}");
    serve_rendezvous(listener).await
}

async fn serve_rendezvous(listener: TcpListener) -> Result<()> {
    let local = listener.local_addr()?;
    let state = Arc::new(RendezvousState::default());
    info!("polaris-p2p rendezvous listening on {local}");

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
    mut stream: TcpStream,
    peer: SocketAddr,
) -> Result<()> {
    let first = read_control(&mut stream)
        .await
        .context("reading first control frame")?;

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
            write_control(
                &mut stream,
                &Control::ServerRegistered {
                    session: session.clone(),
                },
            )
            .await?;
            info!("server sidecar registered session={session} from {peer}");

            while let Some(frame) = rx.recv().await {
                if write_control(&mut stream, &frame).await.is_err() {
                    break;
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
                write_control(
                    &mut stream,
                    &Control::Error {
                        message: "server sidecar is not registered".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            };
            if handle.secret != secret {
                write_control(
                    &mut stream,
                    &Control::Error {
                        message: "invalid p2p session secret".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            }

            let tunnel_id = state.next_tunnel_id.fetch_add(1, Ordering::Relaxed) + 1;
            state.pending.lock().await.insert(tunnel_id, stream);
            if handle
                .tx
                .send(Control::IncomingTunnel {
                    session: session.clone(),
                    tunnel_id,
                })
                .is_err()
            {
                let mut pending = state.pending.lock().await;
                if let Some(mut stream) = pending.remove(&tunnel_id) {
                    write_control(
                        &mut stream,
                        &Control::Error {
                            message: "server sidecar disconnected".into(),
                        },
                    )
                    .await
                    .ok();
                }
                return Ok(());
            }

            let state2 = state.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let stale = state2.pending.lock().await.remove(&tunnel_id);
                if stale.is_some() {
                    warn!("tunnel {tunnel_id} timed out waiting for server accept");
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
                write_control(
                    &mut stream,
                    &Control::Error {
                        message: "invalid p2p session secret".into(),
                    },
                )
                .await
                .ok();
                return Ok(());
            }

            let Some(mut client_stream) = state.pending.lock().await.remove(&tunnel_id) else {
                write_control(
                    &mut stream,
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
                match tokio::io::copy_bidirectional(&mut client_stream, &mut stream).await {
                    Ok((c2s, s2c)) => {
                        info!("tunnel {tunnel_id} closed c2s_bytes={c2s} s2c_bytes={s2c}");
                    }
                    Err(e) => warn!("tunnel {tunnel_id} copy failed: {e}"),
                }
            });
            Ok(())
        }
        other => {
            write_control(
                &mut stream,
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

async fn run_server_sidecar(
    rendezvous: String,
    session: String,
    secret: String,
    target: SocketAddr,
) -> Result<()> {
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
    let mut stream = TcpStream::connect(rendezvous)
        .await
        .with_context(|| format!("connecting rendezvous {rendezvous}"))?;
    write_control(
        &mut stream,
        &Control::RegisterServer {
            session: session.to_string(),
            secret: secret.to_string(),
        },
    )
    .await?;

    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let Some(line) = lines.next_line().await? else {
        anyhow::bail!("rendezvous closed before registration response");
    };
    match serde_json::from_str::<Control>(&line)? {
        Control::ServerRegistered { session } => {
            info!("server sidecar registered session={session}; target={target}");
            println!("POLARIS_P2P_SERVER_READY session={session} target={target}");
        }
        Control::Error { message } => anyhow::bail!("{message}"),
        other => anyhow::bail!("unexpected registration response: {other:?}"),
    }

    while let Some(line) = lines.next_line().await? {
        match serde_json::from_str::<Control>(&line)? {
            Control::IncomingTunnel { tunnel_id, .. } => {
                let rendezvous = rendezvous.to_string();
                let session = session.to_string();
                let secret = secret.to_string();
                tokio::spawn(async move {
                    if let Err(e) =
                        accept_server_tunnel(rendezvous, session, secret, tunnel_id, target).await
                    {
                        warn!("accepting tunnel {tunnel_id} failed: {e:#}");
                    }
                });
            }
            Control::Error { message } => {
                anyhow::bail!("rendezvous error: {message}");
            }
            other => warn!("ignoring control frame: {other:?}"),
        }
    }

    write_half.shutdown().await.ok();
    Ok(())
}

async fn accept_server_tunnel(
    rendezvous: String,
    session: String,
    secret: String,
    tunnel_id: u64,
    target: SocketAddr,
) -> Result<()> {
    let mut local = TcpStream::connect(target)
        .await
        .with_context(|| format!("connecting local polaris-server {target}"))?;
    let mut remote = TcpStream::connect(&rendezvous)
        .await
        .with_context(|| format!("connecting rendezvous {rendezvous}"))?;
    write_control(
        &mut remote,
        &Control::AcceptTunnel {
            session,
            secret,
            tunnel_id,
        },
    )
    .await?;
    info!("server accepted p2p tunnel {tunnel_id}");
    let (c2s, s2c) = tokio::io::copy_bidirectional(&mut remote, &mut local).await?;
    info!("server tunnel {tunnel_id} closed remote_bytes={c2s} local_bytes={s2c}");
    Ok(())
}

async fn run_client_sidecar(
    rendezvous: String,
    session: String,
    secret: String,
    listen: SocketAddr,
) -> Result<()> {
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding local client tunnel on {listen}"))?;
    let local = listener.local_addr()?;
    info!("client sidecar listening on {local}");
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
    mut inbound: TcpStream,
    rendezvous: String,
    session: String,
    secret: String,
) -> Result<()> {
    let mut remote = TcpStream::connect(&rendezvous)
        .await
        .with_context(|| format!("connecting rendezvous {rendezvous}"))?;
    write_control(&mut remote, &Control::OpenTunnel { session, secret }).await?;
    let (local_to_remote, remote_to_local) =
        tokio::io::copy_bidirectional(&mut inbound, &mut remote).await?;
    info!(
        "client tunnel closed local_to_remote_bytes={local_to_remote} remote_to_local_bytes={remote_to_local}"
    );
    Ok(())
}

async fn read_control(stream: &mut TcpStream) -> Result<Control> {
    let mut buf = Vec::with_capacity(256);
    loop {
        let mut byte = [0_u8; 1];
        let n = stream
            .readable()
            .await
            .and_then(|_| stream.try_read(&mut byte));
        match n {
            Ok(0) => anyhow::bail!("connection closed"),
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                buf.push(byte[0]);
                anyhow::ensure!(buf.len() <= 16 * 1024, "control frame too large");
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let text = String::from_utf8(buf).context("control frame must be utf-8")?;
    serde_json::from_str(&text).with_context(|| format!("invalid control frame: {text}"))
}

async fn write_control(stream: &mut TcpStream, frame: &Control) -> Result<()> {
    let mut text = serde_json::to_vec(frame)?;
    text.push(b'\n');
    stream.write_all(&text).await?;
    Ok(())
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn relays_tcp_between_client_and_server_sidecars() -> Result<()> {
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
        let server_rendezvous = rendezvous_addr.to_string();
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
            rendezvous_addr.to_string(),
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
}
