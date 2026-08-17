//! Connection-health heartbeat: ping/pong bookkeeping, health state, and
//! connection metrics. Fully transport- and protocol-agnostic — callers
//! report `record_*` events and poll `check_health`; nothing here knows
//! about WebSockets, parsers, or message types.

pub mod manager;
pub mod metrics;
pub mod state;

pub use manager::HearthbeatManager;
pub use state::HealthStatus;
use tokio_tungstenite::tungstenite::Message;

/// Exchange-specific heartbeat frame format, at the WebSocket `Message`
/// level since venues disagree on what a heartbeat even is (text `"ping"`,
/// JSON payloads, bare WS protocol frames). Implemented by each exchange's
/// message parser; the defaults cover venues using WS protocol frames or
/// simple text-`ping`/`pong`.
pub trait Beating: Send + Sync {
    /// The ping frame to send at each ping interval.
    fn build_ping(&self) -> Message {
        Message::Text("ping".into())
    }

    /// Whether an inbound frame is this exchange's pong.
    fn is_pong(&self, msg: &Message) -> bool {
        match msg {
            Message::Pong(_) => true,
            Message::Text(text) => text.contains("pong"),
            _ => false,
        }
    }

    /// Whether an inbound frame is this exchange's ping (requiring response).
    fn is_ping(&self, msg: &Message) -> bool {
        match msg {
            Message::Ping(_) => true,
            Message::Text(text) => text.contains("ping"),
            _ => false,
        }
    }
}
use std::time::Duration;

/// Simplified configuration for ping/pong behavior
#[derive(Debug, Clone)]
pub struct HearthbeatConfig {
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
    pub health_check_interval: Duration,
    pub max_missed_pongs: u32,
    /// Enable adaptive timeout based on RTT (optional, helps with latency variations)
    pub adaptive_timeout: bool,
    /// Multiplier for adaptive timeout (RTT * multiplier)  
    pub adaptive_multiplier: f64,
    /// Minimum timeout even with good RTT
    pub min_adaptive_timeout: Duration,
    /// Maximum timeout even with bad RTT
    pub max_adaptive_timeout: Duration,
}

impl Default for HearthbeatConfig {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(30),
            pong_timeout: Duration::from_secs(60),
            health_check_interval: Duration::from_secs(10),
            max_missed_pongs: 2,
            adaptive_timeout: false,  // Disabled by default for simplicity
            adaptive_multiplier: 8.0, // RTT * 8 for timeout
            min_adaptive_timeout: Duration::from_secs(10),
            max_adaptive_timeout: Duration::from_secs(90),
        }
    }
}
