//! Polaris client library — native (tokio-tungstenite) and wasm (web-sys).
//!
//! API surface:
//! - [`Client::connect`] — opens a websocket, sends Hello.
//! - [`Client::send`] — fire a Command.
//! - [`Client::events`] — async receiver of inbound `ServerEvent`s.
//!
//! On native, reconnection is handled by the caller; the inbound stream
//! ends when the websocket closes. wasm builds expose the same surface
//! (callbacks pump into a tokio mpsc-equivalent).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use polaris_protocol::{ClientKind, Command, Frame, ServerEvent, PROTOCOL_VERSION};

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(not(target_arch = "wasm32"))]
pub use native::Client;
#[cfg(target_arch = "wasm32")]
pub use wasm::Client;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("connection error: {0}")]
    Connection(String),
    #[error("encode error: {0}")]
    Encode(String),
    #[error("decode error: {0}")]
    Decode(String),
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
    /// WebSocket URL for the runtime API, or the signaling URL when
    /// `transport` is [`Transport::WebRtcDirect`].
    pub url: String,
    pub token: String,
    pub client_id: uuid::Uuid,
    pub client_kind: ClientKind,
    pub transport: Transport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    WebSocket,
    WebRtcDirect,
}

impl Default for Transport {
    fn default() -> Self {
        Self::WebSocket
    }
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
