//! Polaris server library.
//!
//! Wraps `polaris-runtime` behind a WebSocket protocol, plus an HTTP file
//! server for Polaris clients.

pub mod app;
pub mod paths;
pub mod runtime_pool;
pub mod ws;

#[cfg(feature = "docker")]
mod docker;
