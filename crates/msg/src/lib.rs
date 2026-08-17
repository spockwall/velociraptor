//! Core client-message vocabulary shared by the connection layer, the
//! stream engine, and every exchange parser: what a client message can say
//! (`BaseClientMessage`), how raw exchange text turns
//! into messages (`MsgParserTrait`), and the pause/shutdown flags coordinating
//! it all (`SystemControl`). Leaf crate — keep it dependency-light.

pub mod control;

pub use control::SystemControl;

use serde::{Deserialize, Serialize};

/// Trait for exchange-specific message parsers.
///
/// Each parser declares its one output type (`StreamMessage` for most
/// venues, `KalshiCfBenchmarksMessage` for the benchmark feed, …). The
/// connection layer additionally requires `Msg: From<BaseClientMessage>` so
/// it can report lifecycle events in-band — no bespoke constructor trait.
///
/// Heartbeat frame formats are a separate concern — see `heartbeat::Beating`,
/// which parsers also implement.
pub trait MsgParserTrait: Send + Sync {
    /// The message type this parser produces.
    type Msg;

    /// Parse a raw message from the exchange into our standard format
    fn parse_message(&self, text: &str) -> anyhow::Result<Vec<Self::Msg>>;
}

/// Connection lifecycle events, embeddable in any client-message enum.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BaseClientMessage {
    Ping,
    Pong,
    Error(String),
    Connected,
    Disconnected,
}
