//! Record types persisted by the recorder.
//!
//! - `SnapshotRecord` / `TradeRecord` are serialized to **MessagePack** by
//!   `writer.rs` (and by `polymarket_recorder`) via `rmp_serde::to_vec_named`,
//!   one length-prefixed frame per record. They carry no `exchange`/`symbol` —
//!   those are encoded in the file path.
//! - `UserEventRecord` is the **CSV** row for the low-volume user-event stream;
//!   it's flat with no nested fields, and per-variant exclusives (e.g. `fee` on
//!   a fill, `filled`/`status` on an order_update) are `Option<...>` so they
//!   serialize as empty cells where they don't apply.

use crate::event::{BookTicker, LastTradePrice, OrderbookSnapshot, UserEvent};
use protocol::TradeId;
use serde::Serialize;

// ── Snapshots ────────────────────────────────────────────────────────────────

/// One persisted snapshot record (MessagePack).
///
/// Bids and asks are stored as parallel `[price, qty]` arrays, best first; the
/// `depth` argument to `from_snapshot` caps how many levels are kept. Derived
/// metrics (`best_bid_px`, `spread`, `mid`, `wmid`) are intentionally NOT
/// stored — they're recomputed at read time from `bids`/`asks` — so the
/// on-disk record stays small. `exchange`/`symbol` live in the file path.
#[derive(Serialize)]
pub struct SnapshotRecord {
    pub sequence: u64,
    /// Exchange-stamped time in Unix nanoseconds (`0` when the venue sends
    /// none — see [`OrderbookSnapshot::ex_timestamp`]).
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
    pub bids: Vec<(f64, f64)>,
    pub asks: Vec<(f64, f64)>,
}

impl SnapshotRecord {
    pub fn from_snapshot(snap: &OrderbookSnapshot, depth: usize) -> Self {
        Self {
            sequence: snap.sequence,
            ex_timestamp: snap.ex_timestamp,
            recv_timestamp: snap.recv_timestamp,
            bids: snap.bids[..snap.bids.len().min(depth)].to_vec(),
            asks: snap.asks[..snap.asks.len().min(depth)].to_vec(),
        }
    }
}

impl SnapshotRecord {
    /// A book-ticker update is stored as a one-level snapshot, so `*-bbo.mpack`
    /// files share the snapshot schema and readers. `sequence` is the venue
    /// update id.
    pub fn from_book_ticker(t: &BookTicker) -> Self {
        Self {
            sequence: t.sequence,
            ex_timestamp: t.ex_timestamp,
            recv_timestamp: t.recv_timestamp,
            bids: vec![t.best_bid],
            asks: vec![t.best_ask],
        }
    }
}

// ── Trades ──────────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct TradeRecord {
    /// Exchange-stamped trade time in Unix nanoseconds (`0` if none).
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
    pub price: f64,
    pub size: f64,
    /// Taker side: `"BUY"` or `"SELL"`.
    pub side: String,
    pub fee_rate_bps: f64,
    /// Exchange-assigned trade id; an integer for Binance and UUID string for
    /// Kalshi. Omitted for feeds that don't carry one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trade_id: Option<TradeId>,
}

impl TradeRecord {
    pub fn from_trade(trade: &LastTradePrice) -> Self {
        Self {
            ex_timestamp: trade.ex_timestamp,
            recv_timestamp: trade.recv_timestamp,
            price: trade.price,
            size: trade.size,
            side: trade.side.clone(),
            fee_rate_bps: trade.fee_rate_bps,
            trade_id: trade.trade_id.clone(),
        }
    }
}

// ── User events ─────────────────────────────────────────────────────────────

/// Flat row for any `UserEvent` variant. Unused fields are empty strings.
///
/// The discriminator column `type` ∈ {`fill`, `order_update`} lets a
/// spreadsheet user filter rows. Both variants share most columns; per-
/// variant exclusives (e.g. `fee` on fill, `filled`/`status` on order_update)
/// are `Option<...>` and serialize as empty cells where they don't apply.
///
/// `balance` / `position` are not represented — the Polymarket WS user
/// channel does not push them. If we later add a REST poller for those,
/// expand this struct (or fork a separate record) at that point.
#[derive(Serialize)]
pub struct UserEventRecord {
    /// Exchange-stamped event time in Unix nanoseconds (`0` if none).
    pub ex_timestamp: i64,
    /// Local receive time in Unix nanoseconds.
    pub recv_timestamp: i64,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub exchange: String,
    pub symbol: String,
    pub side: String,
    pub px: f64,
    pub qty: f64,
    /// Cumulative filled qty (order_update only; empty for fill rows).
    pub filled: Option<f64>,
    /// Lifecycle state (order_update only).
    pub status: Option<String>,
    /// Fee paid (fill only).
    pub fee: Option<f64>,
    /// Taker order id (fill only; empty for order_update rows).
    pub taker_oid: Option<String>,
    /// Client order id when known (order_update always; fill optionally).
    pub client_oid: Option<String>,
    /// Exchange-side order id. `None` for Polymarket fills (the venue
    /// doesn't expose an order id on trade events — match via
    /// `taker_oid` + `maker_orders` instead).
    pub exchange_oid: Option<String>,
    /// Venue-assigned trade id (fill only; Polymarket emits a UUID).
    pub trade_id: Option<String>,
    /// Exchange-specific maker-order list (fill only, Polymarket today).
    /// Serialised as a JSON string so the value fits in one CSV cell.
    pub maker_orders: Option<String>,
}

impl UserEventRecord {
    pub fn from_event(ev: &UserEvent) -> Self {
        match ev {
            UserEvent::Fill {
                exchange,
                taker_oid,
                client_oid,
                exchange_oid,
                trade_id,
                symbol,
                side,
                px,
                qty,
                fee,
                ex_timestamp,
                recv_timestamp,
                trade_status,
                maker_orders,
            } => Self {
                ex_timestamp: *ex_timestamp,
                recv_timestamp: *recv_timestamp,
                kind: "fill",
                exchange: exchange.clone(),
                symbol: symbol.clone(),
                side: format!("{side:?}").to_lowercase(),
                px: *px,
                qty: *qty,
                filled: None,
                status: trade_status.clone(), // MATCHED/MINED/CONFIRMED
                fee: Some(*fee),
                taker_oid: taker_oid.clone(),
                client_oid: client_oid.clone(),
                exchange_oid: exchange_oid.clone(),
                trade_id: trade_id.clone(),
                maker_orders: maker_orders
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok()),
            },
            UserEvent::OrderUpdate {
                exchange,
                client_oid,
                exchange_oid,
                symbol,
                side,
                px,
                qty,
                filled,
                status,
                ex_timestamp,
                recv_timestamp,
            } => Self {
                ex_timestamp: *ex_timestamp,
                recv_timestamp: *recv_timestamp,
                kind: "order_update",
                exchange: exchange.clone(),
                symbol: symbol.clone(),
                side: format!("{side:?}").to_lowercase(),
                px: *px,
                qty: *qty,
                filled: Some(*filled),
                status: Some(format!("{status:?}").to_lowercase()),
                fee: None,
                taker_oid: None,
                client_oid: Some(client_oid.clone()),
                exchange_oid: Some(exchange_oid.clone()),
                trade_id: None,
                maker_orders: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{ExchangeName, TradeId};

    #[test]
    fn preserves_string_public_trade_ids() {
        let trade = LastTradePrice {
            exchange: ExchangeName::Kalshi,
            symbol: "KXBTC15M-26JUL221200-00".to_string(),
            full_slug: None,
            price: 0.36,
            size: 136.0,
            side: "SELL".to_string(),
            fee_rate_bps: 0.0,
            market: "KXBTC15M-26JUL221200-00".to_string(),
            ex_timestamp: 1_669_149_841_000_000_000,
            recv_timestamp: 1_669_149_841_001_000_000,
            trade_id: Some(TradeId::Text(
                "d91bc706-ee49-470d-82d8-11418bda6fed".to_string(),
            )),
        };

        let record = TradeRecord::from_trade(&trade);
        assert_eq!(record.trade_id, trade.trade_id);
        let payload = rmp_serde::to_vec_named(&record).unwrap();
        let decoded: serde_json::Value = rmp_serde::from_slice(&payload).unwrap();
        assert_eq!(decoded["trade_id"], "d91bc706-ee49-470d-82d8-11418bda6fed");
    }
}
