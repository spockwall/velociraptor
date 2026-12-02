//! Shared wire protocol between Rust services and the Python trading engine.
//!
//! All payloads are msgpack (`rmp-serde`). The Python side mirrors these
//! structs via `msgpack` + `pydantic`. See `docs/protocol.md` and the ZMQ
//! Interface section in `README.md` for socket layout and topic formats.
//!
//! ## Module layout
//!
//! | Module | Contents |
//! |---|---|
//! | `events` | `UserEvent` (fill, order_update, balance, position) |
//! | `orders` | `OrderRequest`, `OrderResponse`, `OrderAction`, `OrderResult`, `OrderError` |
//! | `control` | `ControlMessage` (shutdown, pause, resume, strategy_params) |
//!
//! `OrderbookSnapshot` lives here too — it is the market-data payload
//! serialized on `MARKET_DATA_SOCKET` by `zmq_server::topic::market`.

pub mod control;
pub mod events;
pub mod orders;

use core::fmt;
use serde::{Deserialize, Serialize};

pub use control::ControlMessage;
pub use events::UserEvent;
pub use orders::{
    FillInfo, HeartbeatAck, MarketVersion, OrderAck, OrderAction, OrderError, OrderKind,
    OrderRequest, OrderResponse, OrderResult, OrderStatus, PlaceOne, Side, Tif,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExchangeName {
    Okx,
    Binance,
    BinanceSpot,
    Coinbase,
    Polymarket,
    Hyperliquid,
    Kalshi,
}

impl ExchangeName {
    pub fn to_str(&self) -> &'static str {
        match self {
            ExchangeName::Okx => "okx",
            ExchangeName::Binance => "binance",
            ExchangeName::BinanceSpot => "binance_spot",
            ExchangeName::Coinbase => "coinbase",
            ExchangeName::Polymarket => "polymarket",
            ExchangeName::Hyperliquid => "hyperliquid",
            ExchangeName::Kalshi => "kalshi",
        }
    }
}

impl fmt::Display for ExchangeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_str())
    }
}

/// Error returned when parsing an unrecognised exchange name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownExchange(pub String);

impl fmt::Display for UnknownExchange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown exchange name: {:?}", self.0)
    }
}

impl std::error::Error for UnknownExchange {}

/// Case-insensitive parse of the wire spelling (`"kalshi"`, `"binance_spot"`, …).
impl std::str::FromStr for ExchangeName {
    type Err = UnknownExchange;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "okx" => Ok(ExchangeName::Okx),
            "binance" => Ok(ExchangeName::Binance),
            "binance_spot" => Ok(ExchangeName::BinanceSpot),
            "coinbase" => Ok(ExchangeName::Coinbase),
            "polymarket" => Ok(ExchangeName::Polymarket),
            "hyperliquid" => Ok(ExchangeName::Hyperliquid),
            "kalshi" => Ok(ExchangeName::Kalshi),
            other => Err(UnknownExchange(other.to_string())),
        }
    }
}

/// A (price, quantity) pair.
pub type PriceLevelTuple = (f64, f64);

/// Materialized orderbook snapshot broadcast to subscribers.
///
/// `symbol` is always the **venue asset id** (Polymarket: per-window
/// clobTokenId; Binance: e.g. `btcusdt`). For rolling Polymarket /
/// Kalshi topics the per-window forward hook also stamps
/// `full_slug` (e.g. `btc-updown-15m-1715423400`) so subscribers on
/// the stable rolling topic `polymarket:{base_slug}` can detect
/// rollovers without parsing the topic string. Static exchanges leave
/// `full_slug` as `None`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrderbookSnapshot {
    pub exchange: ExchangeName,
    pub symbol: String,
    /// Window identifier for rolling markets. `None` for static
    /// exchanges and for older encoded snapshots (back-compat).
    #[serde(default)]
    pub full_slug: Option<String>,
    pub sequence: u64,
    /// Exchange-stamped time in Unix nanoseconds, when the venue provides
    /// one (OKX, Polymarket, Hyperliquid, Kalshi delta). `0` when the venue
    /// sends no usable timestamp (Binance depth, Kalshi snapshot).
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds (when we parsed the frame).
    pub recv_timestamp: i64,
    pub best_bid: Option<PriceLevelTuple>,
    pub best_ask: Option<(f64, f64)>,
    pub spread: Option<f64>,
    pub mid: Option<f64>,
    pub wmid: f64,
    pub bids: Vec<(f64, f64)>,
    pub asks: Vec<(f64, f64)>,
}

/// Slim best-bid-ask payload stored in Redis and served by the backend.
///
/// `symbol` is the venue asset id; `full_slug` carries the window
/// identity for rolling Polymarket / Kalshi topics (mirrors
/// [`crate::OrderbookSnapshot`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bba {
    pub exchange: String,
    pub symbol: String,
    #[serde(default)]
    pub full_slug: Option<String>,
    pub sequence: u64,
    /// Exchange-stamped time in Unix nanoseconds (`0` when unavailable).
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
    pub best_bid: Option<(f64, f64)>,
    pub best_ask: Option<(f64, f64)>,
    pub spread: Option<f64>,
}

impl From<&OrderbookSnapshot> for Bba {
    fn from(snap: &OrderbookSnapshot) -> Self {
        Self {
            exchange: snap.exchange.to_str().to_owned(),
            symbol: snap.symbol.clone(),
            full_slug: snap.full_slug.clone(),
            sequence: snap.sequence,
            ex_timestamp: snap.ex_timestamp,
            recv_timestamp: snap.recv_timestamp,
            best_bid: snap.best_bid,
            best_ask: snap.best_ask,
            spread: snap.spread,
        }
    }
}

/// One best-bid/best-ask update from a venue's real-time top-of-book stream
/// (Binance `<symbol>@bookTicker`).
///
/// Distinct from [`OrderbookSnapshot`]: it is not derived from the local
/// book, so it never touches the depth book kept for the same symbol.
/// Published on `MARKET_DATA_SOCKET` with topic `"{exchange}_bbo:{symbol}"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BookTicker {
    pub exchange: ExchangeName,
    pub symbol: String,
    /// Venue update id (Binance `u`). Strictly increasing per symbol — the
    /// engine drops repeated or older ids — and shared with the depth
    /// streams, so the two can be aligned by id.
    pub sequence: u64,
    /// Exchange-stamped time in Unix nanoseconds. `0` on Binance spot, whose
    /// `@bookTicker` carries no time.
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
    /// Best bid `(price, qty)`.
    pub best_bid: PriceLevelTuple,
    /// Best ask `(price, qty)`.
    pub best_ask: PriceLevelTuple,
}

/// Latest [`BookTicker`] per symbol as stored in Redis (`bbo:{exchange}:{symbol}`)
/// and served by the backend for display. Redis holds a conflated view — the
/// full stream goes to ZMQ and the recorder — so `msg_count` lets a reader
/// derive the true message rate between two polls.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BookTickerLatest {
    pub ticker: BookTicker,
    /// Messages published for this symbol since the server started.
    pub msg_count: u64,
}

/// A single matched trade on the public market channel.
///
/// Distinct from `UserEvent::Fill` (which is a private account fill with
/// `client_oid` / `fee` fields). `LastTradePrice` is broadcast to all
/// subscribers on `MARKET_DATA_SOCKET` with topic `"{exchange}:{symbol}:last_trade"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastTradePrice {
    pub exchange: ExchangeName,
    /// Venue asset id (Polymarket: the YES/NO token id).
    /// See [`OrderbookSnapshot::symbol`] for the symbol/full_slug split.
    pub symbol: String,
    /// Window identifier for rolling markets; `None` for static.
    /// See [`OrderbookSnapshot::full_slug`].
    #[serde(default)]
    pub full_slug: Option<String>,
    pub price: f64,
    pub size: f64,
    /// Taker side: `"BUY"` or `"SELL"`.
    pub side: String,
    pub fee_rate_bps: f64,
    /// Condition market hash (Polymarket: `market` field).
    pub market: String,
    /// Exchange-stamped trade time in Unix nanoseconds (Binance `T`,
    /// Polymarket `timestamp`). `0` if the venue sends none.
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
    /// Exchange-assigned trade identifier. Numeric venues remain encoded as
    /// integers while UUID/string venues remain strings.
    #[serde(default)]
    pub trade_id: Option<TradeId>,
}

/// Venue-native public trade identifier.
///
/// Kept untagged so persisted MessagePack/JSON retains the venue's natural
/// representation: Binance IDs are integers and Kalshi IDs are UUID strings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TradeId {
    Numeric(i64),
    Text(String),
}

impl From<i64> for TradeId {
    fn from(value: i64) -> Self {
        Self::Numeric(value)
    }
}

impl From<String> for TradeId {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
