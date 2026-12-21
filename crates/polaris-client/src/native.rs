//! Native (tokio-tungstenite) implementation.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use polaris_protocol::{Command, Frame, ServerEvent};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite;
use tracing::{debug, warn};

use crate::{
    encode_command, frame_command, make_hello, parse_event, ClientError, ConnectOptions, SeqGen,
};

const MAX_WS_PAYLOAD_BYTES: usize = 128 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const OUTBOUND_QUEUE_CAPACITY: usize = 64;
const EVENT_QUEUE_CAPACITY: usize = 256;
const PONG_QUEUE_CAPACITY: usize = 16;

/// A connected client. Each connection has a writer task and a reader task;
/// caller pulls from `events` and pushes via `send`.
pub struct Client {
    seq: SeqGen,
    out_tx: mpsc::Sender<Frame<Command>>,
    events: Mutex<mpsc::Receiver<ServerEvent>>,
    shutdown: watch::Sender<bool>,
    tasks: Vec<AbortHandle>,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Client {
    /// Connect, perform Hello, return a Client ready to send/recv.
    pub async fn connect(opts: ConnectOptions) -> Result<Arc<Self>, ClientError> {
        Self::connect_with_timeout(opts, HANDSHAKE_TIMEOUT).await
    }

    async fn connect_with_timeout(
        opts: ConnectOptions,
        handshake_timeout: Duration,
    ) -> Result<Arc<Self>, ClientError> {
        let ws_config = tungstenite::protocol::WebSocketConfig {
            max_frame_size: Some(MAX_WS_PAYLOAD_BYTES),
            max_message_size: Some(MAX_WS_PAYLOAD_BYTES),
            ..Default::default()
        };

        let seq = SeqGen::default();
        let hello = frame_command(seq.next(), make_hello(&opts));
        let hello_text = encode_command(&hello)?;

        let (sink, stream, initial_event) = tokio::time::timeout(handshake_timeout, async {
            let (ws, _resp) =
                tokio_tungstenite::connect_async_with_config(&opts.url, Some(ws_config), false)
                    .await
                    .map_err(|e| ClientError::Connection(e.to_string()))?;
            let (mut sink, mut stream) = ws.split();

            sink.send(tungstenite::Message::Text(hello_text))
                .await
                .map_err(|e| ClientError::Connection(e.to_string()))?;

            // Wait for HelloAccepted / HelloRejected while servicing Ping/Pong control frames.
            let first = loop {
                match stream.next().await {
                    Some(Ok(tungstenite::Message::Text(t))) => break t,
                    Some(Ok(tungstenite::Message::Ping(payload))) => {
                        sink.send(tungstenite::Message::Pong(payload))
                            .await
                            .map_err(|e| ClientError::Connection(e.to_string()))?;
                    }
                    Some(Ok(tungstenite::Message::Pong(_))) => {}
                    Some(Ok(tungstenite::Message::Binary(_))) => {
                        return Err(ClientError::Connection("unexpected binary frame".into()));
                    }
                    Some(Ok(tungstenite::Message::Close(_))) | None => {
                        return Err(ClientError::Disconnected);
                    }
                    Some(Ok(other)) => {
                        debug!("ignoring pre-handshake frame: {:?}", other);
                    }
                    Some(Err(e)) => return Err(ClientError::Connection(e.to_string())),
                }
            };
            let parsed = parse_event(&first)?;
            if let ServerEvent::HelloRejected { reason } = parsed.payload {
                return Err(ClientError::HelloRejected(reason));
            }
            Ok::<_, ClientError>((sink, stream, parsed.payload))
        })
        .await
        .map_err(|_| ClientError::Connection("handshake timed out".into()))??;

        let (out_tx, mut out_rx) = mpsc::channel::<Frame<Command>>(OUTBOUND_QUEUE_CAPACITY);
        let (in_tx, in_rx) = mpsc::channel::<ServerEvent>(EVENT_QUEUE_CAPACITY);
        let (pong_tx, mut pong_rx) = mpsc::channel::<Vec<u8>>(PONG_QUEUE_CAPACITY);
        let (shutdown_tx, mut writer_shutdown) = watch::channel(false);
        let mut reader_shutdown = shutdown_tx.subscribe();

        // Preserve the handshake event for next_event and try_drain.
        in_tx
            .send(initial_event)
            .await
            .map_err(|_| ClientError::Disconnected)?;

        // Writer task.
        let writer_shutdown_tx = shutdown_tx.clone();
        let writer_handle = tokio::spawn(async move {
            let mut sink = sink;
            loop {
                tokio::select! {
                    biased;
                    changed = writer_shutdown.changed() => {
                        if changed.is_err() || *writer_shutdown.borrow() {
                            break;
                        }
                    }
                    pong = pong_rx.recv() => {
                        let Some(payload) = pong else { break; };
                        if sink.send(tungstenite::Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    frame = out_rx.recv() => {
                        let Some(frame) = frame else { break; };
                        let text = match encode_command(&frame) {
                            Ok(t) => t,
                            Err(e) => {
                                warn!("client encode failed: {e}");
                                continue;
                            }
                        };
                        if sink.send(tungstenite::Message::Text(text)).await.is_err() {
                            break;
                        }
                    }
                }
            }
            // Close outbound channel before flushing Close so `send()` fails immediately.
            out_rx.close();
            drop(out_rx);
            let _ = writer_shutdown_tx.send(true);
            let _ = sink.close().await;
        });

        // Reader task.
        let reader_shutdown_tx = shutdown_tx.clone();
        let reader_handle = tokio::spawn(async move {
            let mut stream = stream;
            loop {
                tokio::select! {
                    biased;
                    changed = reader_shutdown.changed() => {
                        if changed.is_err() || *reader_shutdown.borrow() {
                            break;
                        }
                    }
                    msg = stream.next() => {
                        let Some(msg) = msg else { break; };
                        match msg {
                            Ok(tungstenite::Message::Text(t)) => match parse_event(&t) {
                                Ok(frame) => {
                                    if in_tx.send(frame.payload).await.is_err() {
                                        break;
                                    }
                                }
                                Err(e) => warn!("client decode failed: {e}"),
                            },
                            Ok(tungstenite::Message::Close(_)) => break,
                            Ok(tungstenite::Message::Ping(payload)) => {
                                let _ = pong_tx.try_send(payload);
                            }
                            Ok(tungstenite::Message::Pong(_)) => {}
                            Ok(other) => debug!("ignoring frame: {:?}", other),
                            Err(e) => {
                                warn!("client recv error: {e}");
                                break;
                            }
                        }
                    }
                }
            }
            // Immediately signal writer to exit and close outbound queue.
            let _ = reader_shutdown_tx.send(true);
        });

        Ok(Arc::new(Self {
            seq,
            out_tx,
            events: Mutex::new(in_rx),
            shutdown: shutdown_tx,
            tasks: vec![writer_handle.abort_handle(), reader_handle.abort_handle()],
        }))
    }

    /// Enqueue without blocking. A saturated client can retry after draining events.
    pub fn send(&self, command: Command) -> Result<u64, ClientError> {
        if *self.shutdown.borrow() {
            return Err(ClientError::Disconnected);
        }
        let permit = self.out_tx.try_reserve().map_err(|cause| match cause {
            mpsc::error::TrySendError::Full(_) => ClientError::QueueFull,
            mpsc::error::TrySendError::Closed(_) => ClientError::Disconnected,
        })?;
        let seq = self.seq.next();
        permit.send(frame_command(seq, command));
        Ok(seq)
    }

    /// Wait for the next event. Yields `None` when the connection closed.
    pub async fn next_event(&self) -> Option<ServerEvent> {
        self.events.lock().await.recv().await
    }

    /// Drain all currently-buffered events without blocking.
    pub fn try_drain(&self) -> Vec<ServerEvent> {
        let mut out = Vec::new();
        let Ok(mut g) = self.events.try_lock() else {
            return out;
        };
        while let Ok(ev) = g.try_recv() {
            out.push(ev);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_protocol::ClientKind;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    fn test_opts(url: String) -> ConnectOptions {
        ConnectOptions {
            url,
            token: "test-token".into(),
            client_id: uuid::Uuid::new_v4(),
            client_kind: ClientKind::Cli,
        }
    }

    fn hello_accepted_text(seq: u64) -> String {
        let frame = Frame {
            seq,
            correlation: None,
            payload: ServerEvent::HelloAccepted {
                server_id: uuid::Uuid::new_v4(),
                server_version: "test".into(),
            },
        };
        serde_json::to_string(&frame).unwrap()
    }

    #[test]
    fn queue_pressure_is_distinct_from_disconnect_and_does_not_consume_sequence_numbers() {
        let (out_tx, mut out) = mpsc::channel(1);
        let (shutdown, _) = watch::channel(false);
        let client = Client {
            out_tx,
            seq: SeqGen::default(),
            events: Mutex::new(mpsc::channel(1).1),
            shutdown,
            tasks: Vec::new(),
        };
        assert_eq!(client.send(Command::Ping).unwrap(), 0);
        assert!(matches!(
            client.send(Command::Ping),
            Err(ClientError::QueueFull)
        ));
        assert_eq!(out.try_recv().unwrap().seq, 0);
        assert_eq!(client.send(Command::Ping).unwrap(), 1);
        drop(out);
        assert!(matches!(
            client.send(Command::Ping),
            Err(ClientError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn connect_times_out_when_server_stalls_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            // Read Hello and never reply.
            let _ = ws.next().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let err = Client::connect_with_timeout(test_opts(url), Duration::from_millis(120))
            .await
            .err()
            .expect("handshake should time out");
        assert!(matches!(err, ClientError::Connection(_)), "{err:?}");
        server.abort();
    }

    #[tokio::test]
    async fn connect_handles_pre_handshake_ping_and_pong_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let hello = ws.next().await.unwrap().unwrap();
            assert!(matches!(hello, Message::Text(_)));
            // Send Pong and Ping control frames before HelloAccepted.
            ws.send(Message::Pong(b"stale".to_vec())).await.unwrap();
            ws.send(Message::Ping(b"check".to_vec())).await.unwrap();
            // Client must answer our Ping before handshake completes.
            let reply = ws.next().await.unwrap().unwrap();
            assert_eq!(reply, Message::Pong(b"check".to_vec()));
            ws.send(Message::Text(hello_accepted_text(0)))
                .await
                .unwrap();
            // Hold open briefly until client drops.
            let _ = ws.next().await;
        });

        let client = Client::connect_with_timeout(test_opts(url), Duration::from_secs(3))
            .await
            .unwrap();
        let first = client.next_event().await.unwrap();
        assert!(matches!(first, ServerEvent::HelloAccepted { .. }));
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
    }

    #[tokio::test]
    async fn reader_disconnect_terminates_writer_and_fails_send_immediately() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let _ = ws.next().await;
            ws.send(Message::Text(hello_accepted_text(0)))
                .await
                .unwrap();
            // Close immediately from server side.
            ws.close(None).await.unwrap();
        });

        let client = Client::connect(test_opts(url)).await.unwrap();
        assert!(matches!(
            client.next_event().await,
            Some(ServerEvent::HelloAccepted { .. })
        ));
        // Next event is None once reader observes Close.
        assert!(client.next_event().await.is_none());
        // `send()` must fail immediately with Disconnected instead of silently queueing.
        assert!(matches!(
            client.send(Command::Ping),
            Err(ClientError::Disconnected)
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn burst_events_do_not_starve_heartbeat_and_drop_aborts_background_tasks() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let _ = ws.next().await;
            ws.send(Message::Text(hello_accepted_text(0)))
                .await
                .unwrap();

            // Burst 32 events (well past old capacity 8) without client draining yet.
            for seq in 1..=32u64 {
                let frame = Frame {
                    seq,
                    correlation: None,
                    payload: ServerEvent::Pong,
                };
                ws.send(Message::Text(serde_json::to_string(&frame).unwrap()))
                    .await
                    .unwrap();
            }
            // Send a Ping right after the burst; enlarged event queue lets reader process it.
            ws.send(Message::Ping(b"hb".to_vec())).await.unwrap();
            let pong = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .expect("heartbeat should not be starved by event burst")
                .unwrap()
                .unwrap();
            assert_eq!(pong, Message::Pong(b"hb".to_vec()));

            // Wait for client drop to close the TCP/WS connection immediately.
            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, Message::Close(_)) {
                    break;
                }
            }
            let _ = dropped_tx.send(());
        });

        let client = Client::connect(test_opts(url)).await.unwrap();
        // Wait until all 33 events (HelloAccepted + 32 Pongs) are buffered or heartbeat completes.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let drained = client.try_drain();
        assert!(drained.len() > 8, "expected enlarged queue (>8), got {}", drained.len());

        // Dropping client must immediately abort background tasks and close the connection.
        drop(client);
        tokio::time::timeout(Duration::from_secs(2), dropped_rx)
            .await
            .expect("dropping Client must release the connection promptly")
            .unwrap();
        server.await.unwrap();
    }
}
