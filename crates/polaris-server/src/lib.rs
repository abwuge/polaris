//! Polaris server library.
//!
//! Wraps `polaris-runtime` behind a WebSocket protocol, plus an HTTP file
//! server for the wasm web client.

pub mod app;
pub mod paths;
pub mod runtime_pool;
pub mod ws;
