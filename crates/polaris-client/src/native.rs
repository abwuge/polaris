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
    out_tx: mpsc::Sender<Frame<Command>>,
    events: Mutex<mpsc::Receiver<ServerEvent>>,
}

const MAX_WS_PAYLOAD_BYTES: usize = 128 * 1024 * 1024;

impl Client {
    /// Connect, perform Hello, return a Client ready to send/recv.
    pub async fn connect(opts: ConnectOptions) -> Result<Arc<Self>, ClientError> {
        let ws_config = tungstenite::protocol::WebSocketConfig {
            max_frame_size: Some(MAX_WS_PAYLOAD_BYTES),
            max_message_size: Some(MAX_WS_PAYLOAD_BYTES),
            ..Default::default()
        };
        let (ws, _resp) =
            tokio_tungstenite::connect_async_with_config(&opts.url, Some(ws_config), false)
                .await
                .map_err(|e| ClientError::Connection(e.to_string()))?;
        let (mut sink, mut stream) = ws.split();

        let (out_tx, mut out_rx) = mpsc::channel::<Frame<Command>>(8);
        let (in_tx, in_rx) = mpsc::channel::<ServerEvent>(8);

        let seq = SeqGen::default();
        let hello = frame_command(seq.next(), make_hello(&opts));
        let hello_text = encode_command(&hello)?;
        sink.send(tungstenite::Message::Text(hello_text))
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
        if let ServerEvent::HelloRejected { reason } = parsed.payload {
            return Err(ClientError::HelloRejected(reason));
        }
        // Preserve the handshake event for next_event and try_drain.
        in_tx
            .send(parsed.payload)
            .await
            .map_err(|_| ClientError::Disconnected)?;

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
                if sink.send(tungstenite::Message::Text(text)).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        // Reader task.
        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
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

    /// Enqueue without blocking. A saturated client can retry after draining events.
    pub fn send(&self, command: Command) -> Result<u64, ClientError> {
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

    #[test]
    fn queue_pressure_is_distinct_from_disconnect_and_does_not_consume_sequence_numbers() {
        let (out_tx, mut out) = mpsc::channel(1);
        let client = Client {
            out_tx,
            seq: SeqGen::default(),
            events: Mutex::new(mpsc::channel(1).1),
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
}
