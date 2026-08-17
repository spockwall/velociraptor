//! Stream-processing engine, isolated from the exchange/connection machinery
//! in the `orderbook` crate: the message/event types flowing through it, the
//! typed hook registry, and the engine task itself.

pub mod control;
pub mod engine;
pub mod hooks;
pub mod utils;

pub use control::SystemControl;
pub use engine::{StreamEngine, StreamEngineBus, StreamEngineHandle};
pub use hooks::HookRegistry;

use libs::protocol::{LastTradePrice, OrderbookSnapshot, UserEvent};
use orderbook_core::OrderbookUpdate;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// A (price, quantity) pair.
pub type PriceLevelTuple = (f64, f64);

/// Events emitted on the broadcast channel after each processed message.
#[derive(Clone, Debug)]
pub enum StreamEvent {
    /// Raw wire update emitted BEFORE it is applied to the book.
    OrderbookRaw(OrderbookUpdate),
    /// Full materialized snapshot emitted AFTER the update is applied.
    OrderbookSnapshot(OrderbookSnapshot),
    /// User/private channel event (fills, order updates, positions, balances).
    User(UserEvent),
    /// Public market last-trade event — emitted when a maker/taker order is matched.
    LastTradePrice(LastTradePrice),
    /// Rolling-market snapshot tagged with its base_slug, so the ZMQ server
    /// can publish it on the stable topic `{exchange}:{base_slug}` while the
    /// payload's `symbol` (asset_id) and `full_slug` carry the per-window
    /// identity. Static exchanges keep using `OrderbookSnapshot`.
    RollingSnapshot {
        base_slug: String,
        snap: OrderbookSnapshot,
    },
    /// Rolling-market last-trade tagged with base_slug — same rationale as
    /// `RollingSnapshot`. Published on `{exchange}:{base_slug}:last_trade`.
    RollingLastTradePrice {
        base_slug: String,
        trade: LastTradePrice,
    },
}

/// Source of engine events for downstream consumers (transport layers,
/// observers). Implemented by engine bus handles so subscribers can decouple
/// from the engine's concrete type.
pub trait StreamEventSource: Send + Sync + 'static {
    fn subscribe(&self) -> broadcast::Receiver<StreamEvent>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StreamMessage {
    OrderbookUpdate(OrderbookUpdate),
    UserEvent(UserEvent),
    LastTradePrice(LastTradePrice),
    Base(BaseClientMessage),
}

impl BasicClientMsgTrait for StreamMessage {
    fn connected() -> Self {
        Self::Base(BaseClientMessage::Connected)
    }

    fn disconnected() -> Self {
        Self::Base(BaseClientMessage::Disconnected)
    }

    fn ping() -> Self {
        Self::Base(BaseClientMessage::Ping)
    }

    fn pong() -> Self {
        Self::Base(BaseClientMessage::Pong)
    }

    fn error(error: String) -> Self {
        Self::Base(BaseClientMessage::Error(error))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BaseClientMessage {
    Ping,
    Pong,
    Error(String),
    Connected,
    Disconnected,
}

pub trait BasicClientMsgTrait {
    fn connected() -> Self;
    fn disconnected() -> Self;
    fn ping() -> Self;
    fn pong() -> Self;
    fn error(error: String) -> Self;
}
