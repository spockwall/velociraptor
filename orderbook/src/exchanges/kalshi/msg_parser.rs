use crate::exchanges::kalshi::types::{
    KalshiCfBenchmarksMessage, KalshiCfBenchmarksSourceValue, KalshiCfBenchmarksValue,
    KalshiCfBenchmarksValueMsg, KalshiDeltaMsg, KalshiEnvelope, KalshiSnapshotMsg, KalshiTradeMsg,
    KalshiUserFillMsg, KalshiUserOrderMsg,
};
use crate::types::stream::StreamMessage;
use anyhow::Result;
use msg::MsgParserTrait;
use heartbeat::Beating;
use libs::protocol::{ExchangeName, LastTradePrice, OrderStatus, Side, TradeId, UserEvent};
use libs::time::{now_ns, parse_rfc3339_to_ns};
use orderbook_core::{GenericOrder, OrderbookAction, OrderbookUpdate};
use msg::BaseClientMessage;
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};

pub struct KalshiMessageParser {
    exchange_name: ExchangeName,
}

impl KalshiMessageParser {
    pub fn new() -> Self {
        Self {
            exchange_name: ExchangeName::Kalshi,
        }
    }
}

impl Default for KalshiMessageParser {
    fn default() -> Self {
        Self::new()
    }
}

/// Parser for Kalshi's dedicated `cfbenchmarks_value` channel.
pub struct KalshiCfBenchmarksMessageParser;

impl KalshiCfBenchmarksMessageParser {
    pub fn new() -> Self {
        Self
    }

    fn parse_value(&self, envelope: KalshiEnvelope) -> Result<Vec<KalshiCfBenchmarksMessage>> {
        let Some(sid) = envelope.sid else {
            error!("Kalshi CF Benchmarks: value update is missing sid");
            return Ok(vec![]);
        };
        let Some(seq) = envelope.seq else {
            error!("Kalshi CF Benchmarks: value update is missing seq");
            return Ok(vec![]);
        };

        let msg: KalshiCfBenchmarksValueMsg = match serde_json::from_value(envelope.msg) {
            Ok(msg) => msg,
            Err(err) => {
                error!("Kalshi CF Benchmarks: failed to parse value payload: {err}");
                return Ok(vec![]);
            }
        };

        let source_data: KalshiCfBenchmarksSourceValue = match serde_json::from_str(&msg.data) {
            Ok(data) => data,
            Err(err) => {
                error!("Kalshi CF Benchmarks: failed to parse nested data frame: {err}");
                return Ok(vec![]);
            }
        };

        Ok(vec![KalshiCfBenchmarksMessage::Value(Box::new(
            KalshiCfBenchmarksValue {
                sid,
                seq,
                index_id: msg.index_id,
                received_at: msg.received_at,
                raw_data: msg.data,
                source_data,
                avg_60s_data: msg.avg_60s_data,
                last_60s_windowed_average_15min: msg.last_60s_windowed_average_15min,
                recv_timestamp: now_ns(),
            },
        ))])
    }
}

impl Default for KalshiCfBenchmarksMessageParser {
    fn default() -> Self {
        Self::new()
    }
}

impl MsgParserTrait for KalshiCfBenchmarksMessageParser {
    type Msg = KalshiCfBenchmarksMessage;

    fn parse_message(&self, text: &str) -> Result<Vec<KalshiCfBenchmarksMessage>> {
        let envelope: KalshiEnvelope = match serde_json::from_str(text) {
            Ok(envelope) => envelope,
            Err(err) => {
                error!("Kalshi CF Benchmarks: failed to parse envelope: {err} — {text}");
                return Ok(vec![]);
            }
        };

        match envelope.msg_type.as_str() {
            "cfbenchmarks_value" => self.parse_value(envelope),
            "subscribed" | "subscribe_ack" | "ok" => {
                let sid = envelope
                    .sid
                    .or_else(|| envelope.msg.get("sid").and_then(serde_json::Value::as_u64));
                info!("Kalshi CF Benchmarks: subscription confirmed (sid={sid:?})");
                Ok(vec![])
            }
            "ping" | "pong" => Ok(vec![]),
            "error" => {
                error!("Kalshi CF Benchmarks: received error from server: {text}");
                Ok(vec![KalshiCfBenchmarksMessage::Base(
                    BaseClientMessage::Error(text.to_string()),
                )])
            }
            other => {
                warn!("Kalshi CF Benchmarks: unrecognised message type '{other}', ignoring");
                Ok(vec![])
            }
        }
    }
}

/// Kalshi uses server-initiated pings; we send bare WS ping control frames.
impl Beating for KalshiCfBenchmarksMessageParser {
    fn build_ping(&self) -> Message {
        Message::Ping(Vec::new().into())
    }

    /// Match Kalshi server pings (`{"id": N, "type": "ping"}`) so the
    /// connection can reply.
    fn is_ping(&self, msg: &Message) -> bool {
        match msg {
            Message::Ping(_) => true,
            Message::Text(text) => text.contains("\"ping\""),
            _ => false,
        }
    }

    fn is_pong(&self, msg: &Message) -> bool {
        match msg {
            Message::Pong(_) => true,
            Message::Text(text) => text.contains("\"pong\""),
            _ => false,
        }
    }
}

impl MsgParserTrait for KalshiMessageParser {
    type Msg = StreamMessage;

    fn parse_message(&self, text: &str) -> Result<Vec<StreamMessage>> {
        let envelope: KalshiEnvelope = match serde_json::from_str(text) {
            Ok(e) => e,
            Err(err) => {
                error!("Kalshi: failed to parse envelope: {err} — {text}");
                return Ok(vec![]);
            }
        };

        match envelope.msg_type.as_str() {
            "orderbook_snapshot" => self.parse_snapshot(envelope.msg),
            "orderbook_delta" => self.parse_delta(envelope.msg),
            "trade" => self.parse_trade(envelope.msg),
            "user_order" => self.parse_user_order(envelope.msg),
            "fill" => self.parse_user_fill(envelope.msg),
            "subscribed" | "subscribe_ack" => {
                info!("Kalshi: subscription confirmed (sid={:?})", envelope.sid);
                Ok(vec![])
            }
            "ping" => {
                // Server-initiated ping — infrastructure calls is_ping() and
                // sends our build_ping() response back. Nothing to emit here.
                Ok(vec![])
            }
            "pong" => Ok(vec![]),
            "error" => {
                error!("Kalshi: received error from server: {text}");
                Ok(vec![])
            }
            other => {
                warn!("Kalshi: unrecognised message type '{other}', ignoring");
                Ok(vec![])
            }
        }
    }
}

/// Kalshi uses server-initiated pings: `{"id": N, "type": "ping"}`.
/// We don't send client pings — bare WS ping control frames suffice.
impl Beating for KalshiMessageParser {
    fn build_ping(&self) -> Message {
        Message::Ping(Vec::new().into())
    }

    /// Match Kalshi server pings (`{"id": N, "type": "ping"}`) so the
    /// connection can reply.
    fn is_ping(&self, msg: &Message) -> bool {
        match msg {
            Message::Ping(_) => true,
            Message::Text(text) => text.contains("\"ping\""),
            _ => false,
        }
    }

    fn is_pong(&self, msg: &Message) -> bool {
        match msg {
            Message::Pong(_) => true,
            Message::Text(text) => text.contains("\"pong\""),
            _ => false,
        }
    }
}

impl KalshiMessageParser {
    fn parse_trade(&self, msg: serde_json::Value) -> Result<Vec<StreamMessage>> {
        let trade: KalshiTradeMsg = match serde_json::from_value(msg) {
            Ok(trade) => trade,
            Err(err) => {
                error!("Kalshi: failed to deserialise public trade: {err}");
                return Ok(vec![]);
            }
        };

        let price = match trade.yes_price_dollars.parse::<f64>() {
            Ok(price) => price,
            Err(err) => {
                error!(
                    "Kalshi: failed to parse public trade YES price '{}': {err}",
                    trade.yes_price_dollars
                );
                return Ok(vec![]);
            }
        };
        let size = match trade.count_fp.parse::<f64>() {
            Ok(size) => size,
            Err(err) => {
                error!(
                    "Kalshi: failed to parse public trade count '{}': {err}",
                    trade.count_fp
                );
                return Ok(vec![]);
            }
        };
        let side = match trade.taker_side.to_ascii_lowercase().as_str() {
            "yes" | "buy" => "BUY",
            "no" | "sell" => "SELL",
            other => {
                warn!("Kalshi: unrecognised public trade taker side '{other}'");
                return Ok(vec![]);
            }
        };
        let ticker = trade.market_ticker;

        Ok(vec![StreamMessage::LastTradePrice(LastTradePrice {
            exchange: self.exchange_name,
            symbol: ticker.clone(),
            full_slug: None,
            // The common trade model is from the YES-contract perspective.
            price,
            size,
            side: side.to_string(),
            fee_rate_bps: 0.0,
            market: ticker,
            ex_timestamp: trade.ts_ms.saturating_mul(1_000_000),
            recv_timestamp: now_ns(),
            trade_id: Some(TradeId::Text(trade.trade_id)),
        })])
    }

    fn parse_snapshot(&self, msg: serde_json::Value) -> Result<Vec<StreamMessage>> {
        let snap: KalshiSnapshotMsg = match serde_json::from_value(msg) {
            Ok(s) => s,
            Err(e) => {
                error!("Kalshi: failed to deserialise snapshot msg: {e}");
                return Ok(vec![]);
            }
        };

        let symbol = snap.market_ticker.clone();
        // Kalshi snapshots carry no server timestamp — receive time only.
        let ex_timestamp = 0;
        let recv_timestamp = now_ns();
        let mut orders = Vec::new();

        // Kalshi sends two bid-ladders per market: one for YES buyers, one for
        // NO buyers. A traditional two-sided book is built from the YES
        // contract's perspective: NO bids at price `p` are equivalent to YES
        // asks at `1 - p` (binary-market complement).
        for level in &snap.yes_dollars_fp {
            let (price, qty) = match parse_level(level, "yes", &symbol) {
                Some(v) => v,
                None => continue,
            };
            orders.push(GenericOrder {
                price,
                qty,
                side: "Bid".to_string(),
                symbol: symbol.clone(),
                ex_timestamp,
                recv_timestamp,
            });
        }

        for level in &snap.no_dollars_fp {
            let (price, qty) = match parse_level(level, "no", &symbol) {
                Some(v) => v,
                None => continue,
            };
            orders.push(GenericOrder {
                price: 1.0 - price,
                qty,
                side: "Ask".to_string(),
                symbol: symbol.clone(),
                ex_timestamp,
                recv_timestamp,
            });
        }

        // An empty snapshot is normal: Kalshi sends one immediately on
        // subscribe, and freshly-opened 15-min windows may have zero levels
        // until the first quote arrives. Emit it anyway so the engine
        // registers the book.
        Ok(vec![StreamMessage::OrderbookUpdate(OrderbookUpdate {
            action: OrderbookAction::Snapshot,
            orders,
            symbol,
            ex_timestamp,
            recv_timestamp,
            exchange: self.exchange_name.clone(),
        })])
    }

    fn parse_delta(&self, msg: serde_json::Value) -> Result<Vec<StreamMessage>> {
        let delta: KalshiDeltaMsg = match serde_json::from_value(msg) {
            Ok(d) => d,
            Err(e) => {
                error!("Kalshi: failed to deserialise delta msg: {e}");
                return Ok(vec![]);
            }
        };

        let symbol = delta.market_ticker.clone();

        let price: f64 = match delta.price_dollars.parse() {
            Ok(p) => p,
            Err(_) => {
                error!(
                    "Kalshi: failed to parse delta price '{}'",
                    delta.price_dollars
                );
                return Ok(vec![]);
            }
        };

        let delta_val: f64 = match delta.delta_fp.parse() {
            Ok(d) => d,
            Err(_) => {
                error!("Kalshi: failed to parse delta_fp '{}'", delta.delta_fp);
                return Ok(vec![]);
            }
        };

        // Prefer Kalshi's current millisecond timestamp; retain deprecated
        // RFC3339 `ts` as a fallback for older payloads.
        let ex_timestamp = delta
            .ts_ms
            .map(|ts_ms| ts_ms.saturating_mul(1_000_000))
            .or_else(|| delta.ts.as_deref().map(parse_rfc3339_to_ns))
            .unwrap_or(0);
        let recv_timestamp = now_ns();

        // View the book from the YES contract's perspective: YES-side deltas
        // are bids at `price`; NO-side deltas are asks at `1 - price`.
        let (side, book_price) = match delta.side.to_lowercase().as_str() {
            "yes" => ("Bid", price),
            "no" => ("Ask", 1.0 - price),
            other => {
                error!("Kalshi: unrecognised delta side '{other}'");
                return Ok(vec![]);
            }
        };

        let order = GenericOrder {
            price: book_price,
            // Preserve the sign. Kalshi sends a change in resting contract
            // count, not the new absolute quantity at this level.
            qty: delta_val,
            side: side.to_string(),
            symbol: symbol.clone(),
            ex_timestamp,
            recv_timestamp,
        };

        Ok(vec![StreamMessage::OrderbookUpdate(OrderbookUpdate {
            action: OrderbookAction::Update,
            orders: vec![order],
            symbol,
            ex_timestamp,
            recv_timestamp,
            exchange: self.exchange_name.clone(),
        })])
    }

    // ── User channels (`user_orders` + `fill`) ────────────────────────────────

    fn parse_user_order(&self, msg: serde_json::Value) -> Result<Vec<StreamMessage>> {
        let o: KalshiUserOrderMsg = match serde_json::from_value(msg) {
            Ok(o) => o,
            Err(e) => {
                error!("Kalshi: failed to deserialise user_order event: {e}");
                return Ok(vec![]);
            }
        };

        let Some(side) = kalshi_user_side(
            o.side.as_deref(),
            o.action.as_deref(),
            o.book_side.as_deref(),
        ) else {
            warn!(
                "Kalshi: user_order {} has no resolvable side (side={:?} action={:?} book_side={:?})",
                o.order_id, o.side, o.action, o.book_side
            );
            return Ok(vec![]);
        };

        let px: f64 = o.yes_price_dollars.parse().unwrap_or(0.0);
        let qty: f64 = parse_opt_fp(o.initial_count_fp.as_deref());
        let filled: f64 = parse_opt_fp(o.fill_count_fp.as_deref());

        Ok(vec![StreamMessage::UserEvent(UserEvent::OrderUpdate {
            exchange: "kalshi".into(),
            client_oid: o.client_order_id.unwrap_or_default(),
            exchange_oid: o.order_id,
            symbol: o.ticker,
            side,
            px,
            qty,
            filled,
            status: kalshi_order_status(&o.status, filled),
            ex_timestamp: ms_opt_to_ns(o.last_updated_ts_ms.or(o.created_ts_ms)),
            recv_timestamp: now_ns(),
        })])
    }

    fn parse_user_fill(&self, msg: serde_json::Value) -> Result<Vec<StreamMessage>> {
        let f: KalshiUserFillMsg = match serde_json::from_value(msg) {
            Ok(f) => f,
            Err(e) => {
                error!("Kalshi: failed to deserialise user fill event: {e}");
                return Ok(vec![]);
            }
        };

        let Some(side) = kalshi_user_side(
            Some(f.side.as_str()),
            f.action.as_deref(),
            f.book_side.as_deref(),
        ) else {
            warn!(
                "Kalshi: fill {} has no resolvable side (side={:?} action={:?} book_side={:?})",
                f.trade_id, f.side, f.action, f.book_side
            );
            return Ok(vec![]);
        };

        let px: f64 = f.yes_price_dollars.parse().unwrap_or(0.0);
        let qty: f64 = f.count_fp.parse().unwrap_or(0.0);
        let fee: f64 = parse_opt_fp(f.fee_cost.as_deref());
        let client_oid = f.client_order_id.filter(|id| !id.is_empty());
        let ex_timestamp =
            ms_opt_to_ns(f.ts_ms).max(f.ts.unwrap_or(0).saturating_mul(1_000_000_000));

        // Raw contract-side context rides along as the exchange-specific
        // extension blob — the normalised (side, px) above are YES-perspective,
        // so this preserves what actually traded.
        let extension = serde_json::json!({
            "side": f.side,
            "action": f.action,
            "is_taker": f.is_taker,
            "post_position_fp": f.post_position_fp,
            "subaccount": f.subaccount,
        });

        Ok(vec![StreamMessage::UserEvent(UserEvent::Fill {
            exchange: "kalshi".into(),
            taker_oid: None,
            client_oid,
            exchange_oid: Some(f.order_id),
            trade_id: Some(f.trade_id),
            symbol: f.market_ticker,
            side,
            px,
            qty,
            fee,
            ex_timestamp,
            recv_timestamp: now_ns(),
            trade_status: None,
            maker_orders: Some(extension),
        })])
    }
}

/// Resolve a Kalshi user event's direction on the unified YES-perspective
/// book (the same convention the public trade parser and orderbook use).
///
/// Preference order:
/// 1. `(side, action)` — unambiguous: buying YES / selling NO ⇒ `Buy`,
///    selling YES / buying NO ⇒ `Sell`.
/// 2. `book_side` — Kalshi normalises orders to bids on the YES/NO books,
///    so "bid" ⇒ `Buy`, "ask" ⇒ `Sell` on the YES-perspective book.
/// 3. `side` alone — "yes" ⇒ `Buy`, "no" ⇒ `Sell` (matches how public
///    trades map `taker_side`).
fn kalshi_user_side(
    side: Option<&str>,
    action: Option<&str>,
    book_side: Option<&str>,
) -> Option<Side> {
    let side = side.map(str::to_ascii_lowercase);
    let action = action.map(str::to_ascii_lowercase);
    match (side.as_deref(), action.as_deref()) {
        (Some("yes"), Some("buy")) | (Some("no"), Some("sell")) => return Some(Side::Buy),
        (Some("yes"), Some("sell")) | (Some("no"), Some("buy")) => return Some(Side::Sell),
        _ => {}
    }
    match book_side.map(str::to_ascii_lowercase).as_deref() {
        Some("bid") => return Some(Side::Buy),
        Some("ask") => return Some(Side::Sell),
        _ => {}
    }
    match side.as_deref() {
        Some("yes") => Some(Side::Buy),
        Some("no") => Some(Side::Sell),
        _ => None,
    }
}

/// Map Kalshi's order lifecycle status to the common `OrderStatus`.
fn kalshi_order_status(status: &str, filled: f64) -> OrderStatus {
    match status.to_ascii_lowercase().as_str() {
        "resting" | "pending" => {
            if filled > 0.0 {
                OrderStatus::PartiallyFilled
            } else {
                OrderStatus::New
            }
        }
        "canceled" | "cancelled" => OrderStatus::Canceled,
        "executed" => OrderStatus::Filled,
        "expired" => OrderStatus::Expired,
        other => {
            warn!("Kalshi: unrecognised order status '{other}', mapping to New");
            OrderStatus::New
        }
    }
}

/// Parse an optional fixed-point decimal string, defaulting to `0.0`.
fn parse_opt_fp(raw: Option<&str>) -> f64 {
    raw.and_then(|s| s.parse().ok()).unwrap_or(0.0)
}

/// Convert optional Unix milliseconds to nanoseconds (`0` when absent).
fn ms_opt_to_ns(ms: Option<i64>) -> i64 {
    ms.unwrap_or(0).saturating_mul(1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orderbook::Orderbook;
    use crate::types::stream::StreamMessage;
    use msg::MsgParserTrait;
    use orderbook_core::{OrderbookAction, OrderbookUpdate};

    fn parser() -> KalshiMessageParser {
        KalshiMessageParser::new()
    }

    fn cfbenchmarks_parser() -> KalshiCfBenchmarksMessageParser {
        KalshiCfBenchmarksMessageParser::new()
    }

    fn parse_orderbook_update(raw: &str) -> OrderbookUpdate {
        match parser().parse_message(raw).unwrap().into_iter().next() {
            Some(StreamMessage::OrderbookUpdate(update)) => update,
            other => panic!("expected one orderbook update, got {other:?}"),
        }
    }

    #[test]
    fn parses_cfbenchmarks_value_with_both_averages() {
        let raw = r#"{
            "type": "cfbenchmarks_value",
            "sid": 1,
            "seq": 42,
            "msg": {
                "index_id": "BRTI",
                "received_at": 1710000000123,
                "data": "{\"type\":\"value\",\"id\":\"BRTI\",\"time\":1710000000123,\"value\":\"68000.12\"}",
                "avg_60s_data": {
                    "value": "68000.12000000",
                    "window_size": 3,
                    "window_start_ts_ms": 1709999940123,
                    "window_end_ts_exclusive": 1710000000123
                },
                "last_60s_windowed_average_15min": {
                    "value": "68000.23000000",
                    "window_size": 14,
                    "window_start_ts_ms": 1709999980000,
                    "window_end_ts_exclusive": 1710000000123
                }
            }
        }"#;

        let messages = cfbenchmarks_parser().parse_message(raw).unwrap();
        assert_eq!(messages.len(), 1);

        let KalshiCfBenchmarksMessage::Value(value) = &messages[0] else {
            panic!("expected CF Benchmarks value, got {:?}", messages[0]);
        };
        assert_eq!(value.sid, 1);
        assert_eq!(value.seq, 42);
        assert_eq!(value.index_id, "BRTI");
        assert_eq!(value.received_at, 1710000000123);
        assert_eq!(value.source_data.value_type, "value");
        assert_eq!(value.source_data.id, "BRTI");
        assert_eq!(value.source_data.time, 1710000000123);
        assert_eq!(value.source_data.value, "68000.12");
        assert!(value.raw_data.contains("68000.12"));
        assert_eq!(value.avg_60s_data.value, "68000.12000000");
        assert_eq!(value.avg_60s_data.window_size, 3);
        assert_eq!(
            value
                .last_60s_windowed_average_15min
                .as_ref()
                .unwrap()
                .value,
            "68000.23000000"
        );
        assert!(value.recv_timestamp > 0);
    }

    #[test]
    fn parses_cfbenchmarks_value_without_quarter_hour_average() {
        let raw = r#"{
            "type": "cfbenchmarks_value",
            "sid": 1,
            "seq": 43,
            "msg": {
                "index_id": "ETHUSD_RTI",
                "received_at": 1710000001123,
                "data": "{\"type\":\"value\",\"id\":\"ETHUSD_RTI\",\"time\":1710000001123,\"value\":\"3500.01\"}",
                "avg_60s_data": {
                    "value": "3500.01000000",
                    "window_size": 1,
                    "window_start_ts_ms": 1709999941123,
                    "window_end_ts_exclusive": 1710000001123
                }
            }
        }"#;

        let messages = cfbenchmarks_parser().parse_message(raw).unwrap();
        let KalshiCfBenchmarksMessage::Value(value) = &messages[0] else {
            panic!("expected CF Benchmarks value, got {:?}", messages[0]);
        };
        assert_eq!(value.index_id, "ETHUSD_RTI");
        assert_eq!(value.source_data.value, "3500.01");
        assert!(value.last_60s_windowed_average_15min.is_none());
    }

    #[test]
    fn drops_cfbenchmarks_value_with_malformed_nested_data() {
        let raw = r#"{
            "type": "cfbenchmarks_value",
            "sid": 1,
            "seq": 44,
            "msg": {
                "index_id": "BRTI",
                "received_at": 1710000002123,
                "data": "not-json",
                "avg_60s_data": {
                    "value": "68000.12",
                    "window_size": 1,
                    "window_start_ts_ms": 1709999942123,
                    "window_end_ts_exclusive": 1710000002123
                }
            }
        }"#;

        assert!(cfbenchmarks_parser().parse_message(raw).unwrap().is_empty());
    }

    #[test]
    fn exposes_cfbenchmarks_server_errors() {
        let raw = r#"{"id":9,"type":"error","msg":{"code":24,"msg":"Index IDs required"}}"#;
        let messages = cfbenchmarks_parser().parse_message(raw).unwrap();

        let KalshiCfBenchmarksMessage::Base(BaseClientMessage::Error(message)) = &messages[0]
        else {
            panic!("expected base error, got {:?}", messages[0]);
        };
        assert!(message.contains("Index IDs required"));
    }

    #[test]
    fn parses_public_trade_with_uuid_and_yes_perspective() {
        let raw = r#"{
            "type": "trade",
            "sid": 11,
            "msg": {
                "trade_id": "d91bc706-ee49-470d-82d8-11418bda6fed",
                "market_ticker": "KXBTC15M-26JUL221200-00",
                "yes_price_dollars": "0.360",
                "no_price_dollars": "0.640",
                "count_fp": "136.00",
                "taker_side": "no",
                "taker_outcome_side": "no",
                "taker_book_side": "ask",
                "ts": 1669149841,
                "ts_ms": 1669149841000
            }
        }"#;

        let messages = parser().parse_message(raw).unwrap();
        assert_eq!(messages.len(), 1);
        let StreamMessage::LastTradePrice(trade) = &messages[0] else {
            panic!("expected public trade, got {:?}", messages[0]);
        };

        assert_eq!(trade.symbol, "KXBTC15M-26JUL221200-00");
        assert!((trade.price - 0.36).abs() < 1e-9);
        assert!((trade.size - 136.0).abs() < 1e-9);
        assert_eq!(trade.side, "SELL");
        assert_eq!(trade.ex_timestamp, 1_669_149_841_000_000_000);
        assert_eq!(
            trade.trade_id,
            Some(TradeId::Text(
                "d91bc706-ee49-470d-82d8-11418bda6fed".to_string()
            ))
        );
        assert!(trade.recv_timestamp > 0);
    }

    #[test]
    fn parses_legacy_public_trade_without_new_taker_fields() {
        let raw = r#"{
            "type": "trade",
            "sid": 11,
            "msg": {
                "trade_id": "d91bc706-ee49-470d-82d8-11418bda6fed",
                "market_ticker": "HIGHNY-22DEC23-B53.5",
                "yes_price_dollars": "0.360",
                "no_price_dollars": "0.640",
                "count_fp": "136.00",
                "taker_side": "no",
                "ts": 1669149841,
                "ts_ms": 1669149841000
            }
        }"#;

        let messages = parser().parse_message(raw).unwrap();
        let StreamMessage::LastTradePrice(trade) = &messages[0] else {
            panic!("expected public trade, got {:?}", messages[0]);
        };
        assert_eq!(trade.symbol, "HIGHNY-22DEC23-B53.5");
        assert!((trade.price - 0.36).abs() < 1e-9);
        assert!((trade.size - 136.0).abs() < 1e-9);
        assert_eq!(trade.side, "SELL");
        assert_eq!(trade.ex_timestamp, 1_669_149_841_000_000_000);
        assert_eq!(
            trade.trade_id,
            Some(TradeId::Text(
                "d91bc706-ee49-470d-82d8-11418bda6fed".to_string()
            ))
        );
    }

    /// Real wire payload captured from Kalshi's WebSocket for an
    /// `orderbook_snapshot` frame — fields are string decimals, not cents.
    #[test]
    fn parses_snapshot() {
        let raw = r#"{
            "type": "orderbook_snapshot",
            "sid": 2,
            "seq": 2,
            "msg": {
                "market_ticker": "FED-23DEC-T3.00",
                "market_id": "9b0f6b43-5b68-4f9f-9f02-9a2d1b8ac1a1",
                "yes_dollars_fp": [
                    ["0.0800", "300.00"],
                    ["0.2200", "333.00"]
                ],
                "no_dollars_fp": [
                    ["0.5400", "20.00"],
                    ["0.5600", "146.00"]
                ]
            }
        }"#;

        let msgs = parser().parse_message(raw).unwrap();
        assert_eq!(msgs.len(), 1);

        if let StreamMessage::OrderbookUpdate(u) = &msgs[0] {
            assert_eq!(u.action, OrderbookAction::Snapshot);
            assert_eq!(u.symbol, "FED-23DEC-T3.00");
            assert_eq!(u.orders.len(), 4);

            let bids: Vec<_> = u.orders.iter().filter(|o| o.side == "Bid").collect();
            let asks: Vec<_> = u.orders.iter().filter(|o| o.side == "Ask").collect();
            assert_eq!(bids.len(), 2);
            assert_eq!(asks.len(), 2);

            // YES bid at 0.08 stays as-is; NO bid at 0.54 becomes YES ask at 1 - 0.54 = 0.46.
            assert!((bids[0].price - 0.08).abs() < 1e-9);
            assert!((bids[0].qty - 300.0).abs() < 1e-9);
            assert!((asks[0].price - 0.46).abs() < 1e-9);
            assert!((asks[0].qty - 20.0).abs() < 1e-9);
        } else {
            panic!("Expected OrderbookUpdate");
        }
    }

    /// Real wire payload for an `orderbook_delta` frame: string decimal
    /// `price_dollars` + signed string `delta_fp`.
    #[test]
    fn parses_positive_delta() {
        let raw = r#"{
            "type": "orderbook_delta",
            "sid": 2,
            "seq": 3,
            "msg": {
                "market_ticker": "FED-23DEC-T3.00",
                "market_id": "9b0f6b43-5b68-4f9f-9f02-9a2d1b8ac1a1",
                "price_dollars": "0.960",
                "delta_fp": "54.00",
                "side": "yes",
                "ts": "2022-11-22T20:44:01Z",
                "ts_ms": 1669149841000
            }
        }"#;

        let msgs = parser().parse_message(raw).unwrap();
        assert_eq!(msgs.len(), 1);

        if let StreamMessage::OrderbookUpdate(u) = &msgs[0] {
            assert_eq!(u.action, OrderbookAction::Update);
            assert_eq!(u.orders[0].side, "Bid");
            assert!((u.orders[0].price - 0.960).abs() < 1e-9);
            assert!((u.orders[0].qty - 54.0).abs() < 1e-9);
            assert_eq!(u.ex_timestamp, 1_669_149_841_000_000_000);
        } else {
            panic!("Expected OrderbookUpdate");
        }
    }

    /// Exact payload the user pasted: negative delta on the YES side.
    #[test]
    fn preserves_negative_delta() {
        let raw = r#"{
            "type": "orderbook_delta",
            "sid": 2,
            "seq": 3,
            "msg": {
                "market_ticker": "FED-23DEC-T3.00",
                "market_id": "9b0f6b43-5b68-4f9f-9f02-9a2d1b8ac1a1",
                "price_dollars": "0.960",
                "delta_fp": "-54.00",
                "side": "yes",
                "ts": "2022-11-22T20:44:01Z"
            }
        }"#;

        let msgs = parser().parse_message(raw).unwrap();
        assert_eq!(msgs.len(), 1);

        if let StreamMessage::OrderbookUpdate(u) = &msgs[0] {
            assert_eq!(u.action, OrderbookAction::Update);
            // side: "yes" → bid
            assert_eq!(u.orders[0].side, "Bid");
            assert_eq!(u.orders[0].qty, -54.0);
            assert!((u.orders[0].price - 0.960).abs() < 1e-9);
        } else {
            panic!("Expected OrderbookUpdate");
        }
    }

    /// NO-side delta: price in the book is the complement (`1 - p`) and
    /// the side is Ask.
    #[test]
    fn parses_no_side_delta_as_complemented_ask() {
        let raw = r#"{
            "type": "orderbook_delta",
            "sid": 2,
            "seq": 4,
            "msg": {
                "market_ticker": "FED-23DEC-T3.00",
                "market_id": "9b0f6b43-5b68-4f9f-9f02-9a2d1b8ac1a1",
                "price_dollars": "0.56",
                "delta_fp": "10.00",
                "side": "no",
                "ts": "2022-11-22T20:44:01Z"
            }
        }"#;

        let msgs = parser().parse_message(raw).unwrap();
        if let StreamMessage::OrderbookUpdate(u) = &msgs[0] {
            assert_eq!(u.action, OrderbookAction::Update);
            assert_eq!(u.orders[0].side, "Ask");
            assert!((u.orders[0].price - 0.44).abs() < 1e-9); // 1 - 0.56
            assert!((u.orders[0].qty - 10.0).abs() < 1e-9);
        } else {
            panic!("Expected OrderbookUpdate");
        }
    }

    #[test]
    fn applies_signed_deltas_to_snapshot_quantities() {
        let snapshot = r#"{
            "type": "orderbook_snapshot",
            "sid": 2,
            "seq": 2,
            "msg": {
                "market_ticker": "TEST-MARKET",
                "market_id": "9b0f6b43-5b68-4f9f-9f02-9a2d1b8ac1a1",
                "yes_dollars_fp": [["0.4200", "100.00"]],
                "no_dollars_fp": [["0.4000", "80.00"]]
            }
        }"#;
        let yes_add = r#"{
            "type": "orderbook_delta", "sid": 2, "seq": 3,
            "msg": {
                "market_ticker": "TEST-MARKET",
                "price_dollars": "0.4200",
                "delta_fp": "25.00",
                "side": "yes"
            }
        }"#;
        let yes_reduce = r#"{
            "type": "orderbook_delta", "sid": 2, "seq": 4,
            "msg": {
                "market_ticker": "TEST-MARKET",
                "price_dollars": "0.4200",
                "delta_fp": "-10.00",
                "side": "yes"
            }
        }"#;
        let yes_noop = r#"{
            "type": "orderbook_delta", "sid": 2, "seq": 5,
            "msg": {
                "market_ticker": "TEST-MARKET",
                "price_dollars": "0.4200",
                "delta_fp": "0.00",
                "side": "yes"
            }
        }"#;
        let no_reduce = r#"{
            "type": "orderbook_delta", "sid": 2, "seq": 6,
            "msg": {
                "market_ticker": "TEST-MARKET",
                "price_dollars": "0.4000",
                "delta_fp": "-30.00",
                "side": "no"
            }
        }"#;
        let no_clear = r#"{
            "type": "orderbook_delta", "sid": 2, "seq": 7,
            "msg": {
                "market_ticker": "TEST-MARKET",
                "price_dollars": "0.4000",
                "delta_fp": "-50.00",
                "side": "no"
            }
        }"#;

        let mut book = Orderbook::new("TEST-MARKET".to_string(), ExchangeName::Kalshi);
        book.apply_update(parse_orderbook_update(snapshot));
        assert_eq!(book.best_bid(), Some((0.42, 100.0)));
        assert_eq!(book.best_ask(), Some((0.6, 80.0)));

        book.apply_update(parse_orderbook_update(yes_add));
        assert_eq!(book.best_bid(), Some((0.42, 125.0)));

        book.apply_update(parse_orderbook_update(yes_reduce));
        assert_eq!(book.best_bid(), Some((0.42, 115.0)));

        book.apply_update(parse_orderbook_update(yes_noop));
        assert_eq!(book.best_bid(), Some((0.42, 115.0)));

        book.apply_update(parse_orderbook_update(no_reduce));
        assert_eq!(book.best_ask(), Some((0.6, 50.0)));

        book.apply_update(parse_orderbook_update(no_clear));
        assert_eq!(book.best_ask(), None);
    }

    #[test]
    fn ignores_subscribed_and_ping() {
        let subscribed = r#"{"type":"subscribed","sid":1,"seq":1,"msg":{}}"#;
        assert!(parser().parse_message(subscribed).unwrap().is_empty());

        let ping = r#"{"type":"ping","id":42}"#;
        assert!(parser().parse_message(ping).unwrap().is_empty());
    }

    #[test]
    fn is_ping_detection() {
        let p = parser();
        assert!(p.is_ping(&Message::Text(r#"{"type":"ping","id":1}"#.into())));
        assert!(!p.is_ping(&Message::Text(
            r#"{"type":"orderbook_snapshot","sid":1}"#.into()
        )));
    }

    #[test]
    fn subscription_builder() {
        use crate::exchanges::kalshi::KalshiSubMsgBuilder;
        let msg = KalshiSubMsgBuilder::new()
            .with_orderbook_channel()
            .with_ticker("FED-23DEC-T3.00")
            .with_ticker("PRES-2028")
            .build();
        let v: serde_json::Value = serde_json::from_str(&msg).unwrap();
        assert_eq!(v["cmd"], "subscribe");
        let channels = v["params"]["channels"].as_array().unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0], "orderbook_delta");
        let tickers = v["params"]["market_tickers"].as_array().unwrap();
        assert_eq!(tickers.len(), 2);
        assert_eq!(tickers[0], "FED-23DEC-T3.00");
        assert_eq!(tickers[1], "PRES-2028");
    }

    /// Documented `user_order` payload from the private `user_orders` channel.
    #[test]
    fn parses_user_order_resting() {
        let raw = r#"{
            "type": "user_order",
            "sid": 22,
            "msg": {
                "order_id": "ee587a1c-8b87-4dcf-b721-9f6f790619fa",
                "user_id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890",
                "ticker": "FED-23DEC-T3.00",
                "status": "resting",
                "side": "yes",
                "is_yes": true,
                "outcome_side": "yes",
                "book_side": "bid",
                "yes_price_dollars": "0.3500",
                "fill_count_fp": "0.00",
                "remaining_count_fp": "10.00",
                "initial_count_fp": "10.00",
                "taker_fill_cost_dollars": "0.0000",
                "maker_fill_cost_dollars": "0.0000",
                "taker_fees_dollars": "0.0000",
                "maker_fees_dollars": "0.0000",
                "client_order_id": "my-order-1",
                "created_time": "2024-12-01T10:00:00Z",
                "created_ts_ms": 1733047200000,
                "last_update_time": "2024-12-01T10:05:00Z",
                "last_updated_ts_ms": 1733047500000,
                "subaccount_number": 0
            }
        }"#;

        let messages = parser().parse_message(raw).unwrap();
        assert_eq!(messages.len(), 1);
        let StreamMessage::UserEvent(UserEvent::OrderUpdate {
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
        }) = &messages[0]
        else {
            panic!("expected UserEvent::OrderUpdate, got {:?}", messages[0]);
        };

        assert_eq!(exchange, "kalshi");
        assert_eq!(client_oid, "my-order-1");
        assert_eq!(exchange_oid, "ee587a1c-8b87-4dcf-b721-9f6f790619fa");
        assert_eq!(symbol, "FED-23DEC-T3.00");
        assert_eq!(*side, Side::Buy);
        assert!((px - 0.35).abs() < 1e-9);
        assert!((qty - 10.0).abs() < 1e-9);
        assert_eq!(*filled, 0.0);
        assert_eq!(*status, OrderStatus::New);
        assert_eq!(*ex_timestamp, 1_733_047_500_000_000_000);
        assert!(*recv_timestamp > 0);
    }

    #[test]
    fn maps_user_order_statuses() {
        let build = |status: &str, fill: &str| {
            format!(
                r#"{{"type":"user_order","sid":22,"msg":{{
                    "order_id":"o1","ticker":"T","status":"{status}",
                    "side":"no","book_side":"ask",
                    "yes_price_dollars":"0.4400",
                    "fill_count_fp":"{fill}","initial_count_fp":"10.00",
                    "last_updated_ts_ms":1733047500000
                }}}}"#
            )
        };

        let expect_status = |raw: &str, want: OrderStatus| {
            let messages = parser().parse_message(raw).unwrap();
            let StreamMessage::UserEvent(UserEvent::OrderUpdate { status, side, .. }) =
                &messages[0]
            else {
                panic!("expected order update");
            };
            assert_eq!(*status, want);
            // NO-side order → Sell on the YES-perspective book.
            assert_eq!(*side, Side::Sell);
        };

        expect_status(&build("resting", "0.00"), OrderStatus::New);
        expect_status(&build("resting", "4.00"), OrderStatus::PartiallyFilled);
        expect_status(&build("executed", "10.00"), OrderStatus::Filled);
        expect_status(&build("canceled", "0.00"), OrderStatus::Canceled);
    }

    /// Documented `fill` payload from the private user-fills channel.
    #[test]
    fn parses_user_fill() {
        let raw = r#"{
            "type": "fill",
            "sid": 13,
            "msg": {
                "trade_id": "d91bc706-ee49-470d-82d8-11418bda6fed",
                "order_id": "ee587a1c-8b87-4dcf-b721-9f6f790619fa",
                "market_ticker": "HIGHNY-22DEC23-B53.5",
                "is_taker": true,
                "side": "yes",
                "yes_price_dollars": "0.750",
                "count_fp": "278.00",
                "fee_cost": "0.1200",
                "action": "buy",
                "ts": 1671899397,
                "ts_ms": 1671899397000,
                "post_position_fp": "500.00",
                "purchased_side": "yes",
                "outcome_side": "yes",
                "book_side": "bid",
                "subaccount": 3
            }
        }"#;

        let messages = parser().parse_message(raw).unwrap();
        assert_eq!(messages.len(), 1);
        let StreamMessage::UserEvent(UserEvent::Fill {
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
            trade_status,
            maker_orders,
            ..
        }) = &messages[0]
        else {
            panic!("expected UserEvent::Fill, got {:?}", messages[0]);
        };

        assert_eq!(exchange, "kalshi");
        assert_eq!(*taker_oid, None);
        assert_eq!(*client_oid, None);
        assert_eq!(
            exchange_oid.as_deref(),
            Some("ee587a1c-8b87-4dcf-b721-9f6f790619fa")
        );
        assert_eq!(
            trade_id.as_deref(),
            Some("d91bc706-ee49-470d-82d8-11418bda6fed")
        );
        assert_eq!(symbol, "HIGHNY-22DEC23-B53.5");
        assert_eq!(*side, Side::Buy);
        assert!((px - 0.75).abs() < 1e-9);
        assert!((qty - 278.0).abs() < 1e-9);
        assert!((fee - 0.12).abs() < 1e-9);
        assert_eq!(*ex_timestamp, 1_671_899_397_000_000_000);
        assert_eq!(*trade_status, None);

        let ext = maker_orders.as_ref().expect("extension blob");
        assert_eq!(ext["side"], "yes");
        assert_eq!(ext["action"], "buy");
        assert_eq!(ext["is_taker"], true);
        assert_eq!(ext["post_position_fp"], "500.00");
        assert_eq!(ext["subaccount"], 3);
    }

    /// Selling NO contracts is buying YES exposure — the normalised side must
    /// come from the (side, action) pair, not from `side` alone.
    #[test]
    fn user_fill_sell_no_normalises_to_buy() {
        let raw = r#"{
            "type": "fill",
            "sid": 13,
            "msg": {
                "trade_id": "t2",
                "order_id": "o2",
                "market_ticker": "KXBTC15M-26JUL221200-00",
                "is_taker": false,
                "side": "no",
                "action": "sell",
                "yes_price_dollars": "0.400",
                "count_fp": "5.00",
                "ts_ms": 1671899397000
            }
        }"#;

        let messages = parser().parse_message(raw).unwrap();
        let StreamMessage::UserEvent(UserEvent::Fill { side, px, .. }) = &messages[0] else {
            panic!("expected fill");
        };
        assert_eq!(*side, Side::Buy);
        assert!((px - 0.40).abs() < 1e-9);
    }
}

/// Parse a `[price_str, size_str]` level pair, logging errors on failure.
fn parse_level(level: &[String; 2], side: &str, symbol: &str) -> Option<(f64, f64)> {
    let price: f64 = match level[0].parse() {
        Ok(p) => p,
        Err(_) => {
            error!(
                "Kalshi: failed to parse {side} price '{}' for {symbol}",
                level[0]
            );
            return None;
        }
    };
    let qty: f64 = match level[1].parse() {
        Ok(q) => q,
        Err(_) => {
            error!(
                "Kalshi: failed to parse {side} size '{}' for {symbol}",
                level[1]
            );
            return None;
        }
    };
    Some((price, qty))
}
