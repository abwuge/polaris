//! Native WebSocket client.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use polaris_protocol::{ClientKind, Command, Frame, ServerEvent, PROTOCOL_VERSION};

mod native;
pub use native::Client;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("connection error: {0}")]
    Connection(String),
    #[error("encode error: {0}")]
    Encode(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("outgoing command queue full")]
    QueueFull,
    #[error("disconnected")]
    Disconnected,
    #[error("hello rejected: {0}")]
    HelloRejected(String),
}

/// Strictly-monotonic per-client sequence numbers.
#[derive(Default)]
pub struct SeqGen(AtomicU64);

impl SeqGen {
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub url: String,
    pub token: String,
    pub client_id: uuid::Uuid,
    pub client_kind: ClientKind,
}

pub fn make_hello(opts: &ConnectOptions) -> Command {
    Command::Hello {
        token: opts.token.clone(),
        client_id: opts.client_id,
        client_kind: opts.client_kind,
        protocol_version: PROTOCOL_VERSION.to_string(),
    }
}

pub fn frame_command(seq: u64, command: Command) -> Frame<Command> {
    Frame {
        seq,
        correlation: None,
        payload: command,
    }
}

pub(crate) fn parse_event(text: &str) -> Result<Frame<ServerEvent>, ClientError> {
    serde_json::from_str(text).map_err(|e| ClientError::Decode(e.to_string()))
}

pub(crate) fn encode_command(frame: &Frame<Command>) -> Result<String, ClientError> {
    serde_json::to_string(frame).map_err(|e| ClientError::Encode(e.to_string()))
}

/// Simple Arc holder for a client so different threads can share one.
pub type SharedClient = Arc<Client>;
