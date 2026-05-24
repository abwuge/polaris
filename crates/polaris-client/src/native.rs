//! Native (tokio-tungstenite) implementation.

use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use polaris_protocol::{Command, Frame, ServerEvent};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite;
use tracing::{debug, warn};

use crate::{
    encode_command, frame_command, make_hello, parse_event, ClientError, ConnectOptions, SeqGen,
};

/// A connected client. Each connection has a writer task and a reader task;
/// caller pulls from `events` and pushes via `send`.
pub struct Client {
    seq: SeqGen,
    out_tx: mpsc::UnboundedSender<Frame<Command>>,
    events: Mutex<mpsc::UnboundedReceiver<ServerEvent>>,
}

impl Client {
    /// Connect, perform Hello, return a Client ready to send/recv.
    pub async fn connect(opts: ConnectOptions) -> Result<Arc<Self>, ClientError> {
        let (ws, _resp) = tokio_tungstenite::connect_async(&opts.url)
            .await
            .map_err(|e| ClientError::Connection(e.to_string()))?;
        let (mut sink, mut stream) = ws.split();

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Frame<Command>>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<ServerEvent>();

        let seq = SeqGen::default();
        let hello = frame_command(seq.next(), make_hello(&opts));
        let hello_text = encode_command(&hello)?;
        sink.send(tungstenite::Message::Text(hello_text.into()))
            .await
            .map_err(|e| ClientError::Connection(e.to_string()))?;

        // Wait for HelloAccepted / HelloRejected.
        let first = match stream.next().await {
            Some(Ok(tungstenite::Message::Text(t))) => t,
            Some(Ok(tungstenite::Message::Binary(_))) => {
                return Err(ClientError::Connection("unexpected binary frame".into()))
            }
            Some(Err(e)) => return Err(ClientError::Connection(e.to_string())),
            _ => return Err(ClientError::Disconnected),
        };
        let parsed = parse_event(&first)?;
        match parsed.payload {
            ServerEvent::HelloAccepted { .. } => {
                // Forward this Hello response too so callers can see it if they want.
                let _ = in_tx.send(parsed.payload.clone());
            }
            ServerEvent::HelloRejected { reason } => {
                return Err(ClientError::HelloRejected(reason));
            }
            other => {
                let _ = in_tx.send(other);
            }
        }

        // Writer task.
        tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                let text = match encode_command(&frame) {
                    Ok(t) => t,
                    Err(e) => {
                        warn!("client encode failed: {e}");
                        continue;
                    }
                };
                if sink
                    .send(tungstenite::Message::Text(text.into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        // Reader task.
        let in_tx2 = in_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                match msg {
                    Ok(tungstenite::Message::Text(t)) => match parse_event(&t) {
                        Ok(frame) => {
                            if in_tx2.send(frame.payload).is_err() {
                                break;
                            }
                        }
                        Err(e) => warn!("client decode failed: {e}"),
                    },
                    Ok(tungstenite::Message::Close(_)) => break,
                    Ok(tungstenite::Message::Ping(_)) | Ok(tungstenite::Message::Pong(_)) => {}
                    Ok(other) => debug!("ignoring frame: {:?}", other),
                    Err(e) => {
                        warn!("client recv error: {e}");
                        break;
                    }
                }
            }
        });

        Ok(Arc::new(Self {
            seq,
            out_tx,
            events: Mutex::new(in_rx),
        }))
    }

    pub fn send(&self, command: Command) -> Result<u64, ClientError> {
        let seq = self.seq.next();
        let frame = frame_command(seq, command);
        self.out_tx
            .send(frame)
            .map_err(|_| ClientError::Disconnected)?;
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
