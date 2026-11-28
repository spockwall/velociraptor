//! Stream-processing engine, isolated from the exchange/connection machinery
//! in the `orderbook` crate: the message/event types flowing through it, the
//! typed hook registry, and the engine task itself.

pub mod engine;
pub mod hooks;
pub mod utils;

pub use engine::{StreamEngine, StreamEngineBus, StreamEngineHandle};
pub use hooks::HookRegistry;

use msg::BaseClientMessage;
use orderbook_core::OrderbookUpdate;
use protocol::{BookTicker, LastTradePrice, OrderbookSnapshot, UserEvent};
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
    /// Real-time best bid/ask update, already de-duplicated by update id.
    BookTicker(BookTicker),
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
    BookTicker(BookTicker),
    Base(BaseClientMessage),
}

impl From<BaseClientMessage> for StreamMessage {
    fn from(base: BaseClientMessage) -> Self {
        Self::Base(base)
    }
}
