//! Polaris server library.
//!
//! Wraps `polaris-runtime` behind a WebSocket protocol, plus an HTTP file
//! server for Polaris clients.

pub mod app;
pub mod autonomous;
pub mod autonomous_notify;
pub mod git_commits;
pub mod maintenance;
pub mod paths;
pub mod runtime_pool;
pub mod worktree_coordinator;
pub mod ws;

mod model_plugin;
pub mod plugins;
