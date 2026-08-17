//! Core limit-orderbook data structure, isolated from the connection /
//! exchange machinery in the `orderbook` crate so it can be consumed (and
//! tested) on its own.

pub mod orderbook;
pub use orderbook::{Orderbook, PriceLevel};

use libs::protocol::ExchangeName;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GenericOrder {
    pub price: f64,
    pub side: String,
    pub qty: f64,
    pub symbol: String,
    /// Exchange-stamped time in Unix nanoseconds (`0` when the venue sends
    /// none). Mirrors the parent [`OrderbookUpdate::ex_timestamp`].
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OrderbookLevel {
    LevelOne,
    LevelTwo,
    LevelThree,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrderInfo {
    pub price: f64,
    pub side: OrderSide,
    pub qty: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderbookAction {
    Snapshot,
    Update,
    Insert,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OrderSide {
    Ask,
    Bid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderbookUpdate {
    pub action: OrderbookAction,
    pub orders: Vec<GenericOrder>,
    pub symbol: String,
    /// Exchange-stamped time in Unix nanoseconds when the venue provides one
    /// (OKX, Polymarket, Hyperliquid, Kalshi delta); `0` otherwise (Binance
    /// depth, Kalshi snapshot).
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
    pub exchange: ExchangeName,
}
