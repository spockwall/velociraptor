//! Generic exchange WebSocket connection layer, isolated from the
//! per-exchange implementations in the `orderbook` crate: the `ClientBase`
//! connect/reconnect loop, connection config/constants, the client and
//! parser traits, the heartbeat manager, and the Kalshi WS upgrade-header
//! adapter (the one venue whose auth rides on the upgrade request itself).

pub mod auth;
pub mod client;
pub mod configs;
pub mod constants;

pub use client::ClientBase;
pub use configs::ClientConfig;
pub use constants::PAUSE_DELAY;

use anyhow::Result;
use async_trait::async_trait;

/// HTTP headers to inject on the WebSocket upgrade request.
/// A simple list of (name, value) pairs. Kalshi replaces its list immediately
/// before each connection attempt because its timestamp/signature are time-bound.
pub type AuthHeader = Vec<(String, String)>;

/// Trait for exchange-specific connections
#[async_trait]
pub trait ClientExecutable: Send + Sync {
    /// Start the connection and run until stopped
    async fn run(&mut self) -> Result<()>;
}
