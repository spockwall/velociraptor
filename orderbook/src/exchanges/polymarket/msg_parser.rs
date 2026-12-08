use crate::exchanges::polymarket::types::{
    PolyLastTradePriceEvent, PolyOrderEvent, PolyTradeEvent, PolymarketBookEvent,
    PolymarketPriceChangeEvent,
};
use crate::types::stream::StreamMessage;
use anyhow::Result;
use clock::TimestampParser;
use clock::now_ns;
use heartbeat::Beating;
use msg::MsgParserTrait;
use orderbook_core::{GenericOrder, OrderbookAction, OrderbookUpdate};
use protocol::{ExchangeName, LastTradePrice, OrderStatus, Side, UserEvent};
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};

/// Which Polymarket WS channel this parser instance is bound to.
///
/// Two channels exist (`/ws/market` vs `/ws/user`) and they have *different*
/// keepalive expectations:
///
///   - **Market channel**: no application-level pings required. The server
///     happily holds the connection open between messages.
///   - **User channel**: client must send the literal text `"PING"` every
///     ~50s as a text frame. Server replies with text `"PONG"`. Without
///     this the server idle-disconnects after a few minutes.
///
/// `build_ping` keys off this so each WS gets the right keepalive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolymarketChannel {
    Market,
    User,
}

/// Parses all Polymarket WebSocket messages — both public market-channel events
/// and private user-channel events — into [`StreamMessage`].
///
/// ## Market channel events (`type: "market"` subscription)
/// - `"book"` → `StreamMessage::OrderbookUpdate` with `action: Snapshot`
/// - `"price_change"` → `StreamMessage::OrderbookUpdate` with `action: Update|Delete`
/// - `"last_trade_price"` → `StreamMessage::LastTradePrice`
///
/// ## User channel events (`type: "user"` subscription)
/// - `"order"` → `StreamMessage::UserEvent(UserEvent::OrderUpdate)`
/// - `"trade"` → `StreamMessage::UserEvent(UserEvent::Fill)`
pub struct PolymarketMessageParser {
    exchange_name: ExchangeName,
    channel: PolymarketChannel,
}

impl PolymarketMessageParser {
    /// Build a parser for the public market channel. Default for back-compat.
    pub fn new() -> Self {
        Self::for_channel(PolymarketChannel::Market)
    }

    /// Build a parser for the private user channel.
    pub fn for_user() -> Self {
        Self::for_channel(PolymarketChannel::User)
    }

    pub fn for_channel(channel: PolymarketChannel) -> Self {
        Self {
            exchange_name: ExchangeName::Polymarket,
            channel,
        }
    }
}

impl Default for PolymarketMessageParser {
    fn default() -> Self {
        Self::new()
    }
}

impl MsgParserTrait for PolymarketMessageParser {
    type Msg = StreamMessage;

    fn parse_message(&self, text: &str) -> Result<Vec<StreamMessage>> {
        let value: serde_json::Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                if text.trim().eq_ignore_ascii_case("pong") {
                    return Ok(vec![]);
                }
                error!("Polymarket: failed to parse JSON: {e} — {text}");
                return Ok(vec![]);
            }
        };

        // All server messages are JSON arrays: [] (ack) or [{...event...}, ...]
        let events: Vec<serde_json::Value> = if value.is_array() {
            value.as_array().cloned().unwrap_or_default()
        } else {
            vec![value]
        };

        let mut messages = Vec::new();
        for event in &events {
            let Some(et) = event.get("event_type").and_then(|v| v.as_str()) else {
                // Empty array [] = subscription ack; single object without event_type = ignored.
                if !event.is_null() && !events.is_empty() {
                    info!("Polymarket: message without event_type (ack?): {event}");
                }
                continue;
            };

            match et {
                "book" => messages.extend(self.parse_book(event)?),
                "price_change" => messages.extend(self.parse_price_change(event)?),
                "order" => {
                    if let Some(msg) = self.parse_order(event) {
                        messages.push(msg);
                    }
                }
                "trade" => {
                    if let Some(msg) = self.parse_trade(event) {
                        messages.push(msg);
                    }
                }
                "last_trade_price" => {
                    if let Some(msg) = self.parse_last_trade_price(event) {
                        messages.push(msg);
                    }
                }
                _ => {} // tick_size_change, best_bid_ask, etc. — silently ignore
            }
        }
        Ok(messages)
    }
}

impl Beating for PolymarketMessageParser {
    /// Client sends `"PING"` every ~50s **on the user channel only**;
    /// server replies `"PONG"`. The market channel doesn't require
    /// application-level pings — send a WS-protocol ping frame instead
    /// (auto-pong by tungstenite handles the server side for free).
    fn build_ping(&self) -> Message {
        match self.channel {
            PolymarketChannel::User => Message::Text("PING".into()),
            PolymarketChannel::Market => Message::Ping(Vec::new().into()),
        }
    }

    fn is_pong(&self, msg: &Message) -> bool {
        match msg {
            Message::Pong(_) => true,
            Message::Text(text) => text.trim().eq_ignore_ascii_case("pong"),
            _ => false,
        }
    }

    /// Polymarket never sends application-level pings.
    fn is_ping(&self, msg: &Message) -> bool {
        matches!(msg, Message::Ping(_))
    }
}

impl PolymarketMessageParser {
    // ── Market channel ────────────────────────────────────────────────────────

    fn parse_book(&self, value: &serde_json::Value) -> Result<Vec<StreamMessage>> {
        let event: PolymarketBookEvent = match serde_json::from_value(value.clone()) {
            Ok(e) => e,
            Err(e) => {
                error!("Polymarket: failed to parse book event: {e}");
                return Ok(vec![]);
            }
        };

        let symbol = event.asset_id.clone();
        let ex_timestamp = TimestampParser::parse_ms(&event.timestamp);
        let recv_timestamp = now_ns();
        let mut orders = Vec::new();

        for ask in &event.asks {
            let Ok(price) = ask.price.parse::<f64>() else {
                continue;
            };
            let Ok(qty) = ask.size.parse::<f64>() else {
                continue;
            };
            orders.push(GenericOrder {
                price,
                side: "Ask".to_string(),
                qty,
                symbol: symbol.clone(),
                ex_timestamp,
                recv_timestamp,
            });
        }

        for bid in &event.bids {
            let Ok(price) = bid.price.parse::<f64>() else {
                continue;
            };
            let Ok(qty) = bid.size.parse::<f64>() else {
                continue;
            };
            orders.push(GenericOrder {
                price,
                side: "Bid".to_string(),
                qty,
                symbol: symbol.clone(),
                ex_timestamp,
                recv_timestamp,
            });
        }

        if orders.is_empty() {
            return Ok(vec![]);
        }

        Ok(vec![StreamMessage::OrderbookUpdate(OrderbookUpdate {
            action: OrderbookAction::Snapshot,
            orders,
            symbol,
            ex_timestamp,
            recv_timestamp,
            exchange: self.exchange_name,
        })])
    }

    fn parse_price_change(&self, value: &serde_json::Value) -> Result<Vec<StreamMessage>> {
        let event: PolymarketPriceChangeEvent = match serde_json::from_value(value.clone()) {
            Ok(e) => e,
            Err(e) => {
                error!("Polymarket: failed to parse price_change event: {e}");
                return Ok(vec![]);
            }
        };

        let ex_timestamp = TimestampParser::parse_ms(&event.timestamp);
        let recv_timestamp = now_ns();

        // Each price change is independent: qty==0 → Delete, qty>0 → Update.
        // Emit one StreamMessage per change so actions are never mixed across levels.
        let mut messages_acc: Vec<StreamMessage> = Vec::new();

        for change in &event.price_changes {
            let Ok(price) = change.price.parse::<f64>() else {
                error!("Polymarket: failed to parse price: {}", change.price);
                continue;
            };
            let Ok(qty) = change.size.parse::<f64>() else {
                error!("Polymarket: failed to parse qty: {}", change.size);
                continue;
            };

            let action = if qty == 0.0 {
                OrderbookAction::Delete
            } else {
                OrderbookAction::Update
            };

            let side = match change.side.as_str() {
                "BUY" => "Bid",
                "SELL" => "Ask",
                other => {
                    warn!("Polymarket: unknown side '{other}', skipping");
                    continue;
                }
            };

            messages_acc.push(StreamMessage::OrderbookUpdate(OrderbookUpdate {
                action,
                orders: vec![GenericOrder {
                    price,
                    side: side.to_string(),
                    qty,
                    symbol: change.asset_id.clone(),
                    ex_timestamp,
                    recv_timestamp,
                }],
                symbol: change.asset_id.clone(),
                ex_timestamp,
                recv_timestamp,
                exchange: self.exchange_name,
            }));
        }

        Ok(messages_acc)
    }

    // ── User channel ──────────────────────────────────────────────────────────

    fn parse_order(&self, value: &serde_json::Value) -> Option<StreamMessage> {
        let o: PolyOrderEvent = match serde_json::from_value(value.clone()) {
            Ok(v) => v,
            Err(e) => {
                error!("Polymarket: failed to deserialise order event: {e}");
                return None;
            }
        };

        let side = parse_side(&o.side)?;
        let px: f64 = o.price.parse().unwrap_or(0.0);
        let qty: f64 = o.original_size.parse().unwrap_or(0.0);
        let matched: f64 = o.size_matched.parse().unwrap_or(0.0);

        Some(StreamMessage::UserEvent(UserEvent::OrderUpdate {
            exchange: "polymarket".into(),
            client_oid: o.owner, // Polymarket uses owner UUID, no client OID
            exchange_oid: o.id,
            symbol: o.asset_id,
            side,
            px,
            qty,
            filled: matched,
            status: order_status(&o.order_type, &o.status, matched, qty),
            ex_timestamp: TimestampParser::parse_ms(&o.timestamp),
            recv_timestamp: now_ns(),
        }))
    }

    fn parse_trade(&self, value: &serde_json::Value) -> Option<StreamMessage> {
        let t: PolyTradeEvent = match serde_json::from_value(value.clone()) {
            Ok(v) => v,
            Err(e) => {
                error!("Polymarket: failed to deserialise trade event: {e}");
                return None;
            }
        };

        let side = parse_side(&t.side)?;
        let px: f64 = t.price.parse().unwrap_or(0.0);
        let qty: f64 = t.size.parse().unwrap_or(0.0);

        // Empty taker_order_id (Polymarket sometimes omits it for self-trades
        // or batched fills) → `None`. Same approach for the maker_orders blob.
        let taker_oid = if t.taker_order_id.is_empty() {
            None
        } else {
            Some(t.taker_order_id)
        };
        let maker_orders = if t.maker_orders.is_empty() {
            None
        } else {
            serde_json::to_value(&t.maker_orders).ok()
        };

        // Trade lifecycle status (MATCHED → MINED → CONFIRMED, or
        // RETRYING / FAILED). Kept as the raw venue string so new
        // states surface without a code change.
        let trade_status = if t.status.is_empty() {
            None
        } else {
            Some(t.status.clone())
        };

        Some(StreamMessage::UserEvent(UserEvent::Fill {
            exchange: "polymarket".into(),
            taker_oid,
            // Polymarket trade events don't carry a client_oid distinct from
            // the taker_oid; downstream consumers can match the fill to
            // placed orders via `taker_oid` + `maker_orders`.
            client_oid: None,
            // Polymarket's trade event carries a trade UUID (`t.id`), NOT
            // an order id, so `exchange_oid` stays `None`. The UUID lives
            // in `trade_id` below.
            exchange_oid: None,
            trade_id: Some(t.id),
            symbol: t.asset_id,
            side,
            px,
            qty,
            fee: 0.0, // Polymarket does not include fee in the trade event
            ex_timestamp: TimestampParser::parse_ms(&t.timestamp),
            recv_timestamp: now_ns(),
            trade_status,
            maker_orders,
        }))
    }

    fn parse_last_trade_price(&self, value: &serde_json::Value) -> Option<StreamMessage> {
        let e: PolyLastTradePriceEvent = match serde_json::from_value(value.clone()) {
            Ok(v) => v,
            Err(err) => {
                error!("Polymarket: failed to deserialise last_trade_price: {err}");
                return None;
            }
        };
        Some(StreamMessage::LastTradePrice(LastTradePrice {
            exchange: self.exchange_name,
            symbol: e.asset_id,
            full_slug: None,
            price: e.price.parse().ok()?,
            size: e.size.parse().ok()?,
            side: e.side,
            fee_rate_bps: e.fee_rate_bps.parse().unwrap_or(0.0),
            market: e.market,
            ex_timestamp: TimestampParser::parse_ms(&e.timestamp),
            recv_timestamp: now_ns(),
            trade_id: None,
        }))
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn parse_side(raw: &str) -> Option<Side> {
    match raw.to_uppercase().as_str() {
        "BUY" => Some(Side::Buy),
        "SELL" => Some(Side::Sell),
        other => {
            warn!("Polymarket: unknown side '{other}'");
            None
        }
    }
}

/// Map the `type` field of a Polymarket order event to our `OrderStatus`.
///
/// | Polymarket `type` | Meaning          | Maps to              |
/// |-------------------|------------------|----------------------|
/// | `"PLACEMENT"`     | Order placed      | `New`               |
/// | `"MATCH"`         | Fully matched     | `Filled`            |
/// | `"CANCELLATION"`  | Order cancelled   | `Canceled`          |
/// | `"UPDATE"`        | Partial fill      | `PartiallyFilled`   |
fn parse_order_type(raw: &str) -> OrderStatus {
    match raw.to_uppercase().as_str() {
        "PLACEMENT" => OrderStatus::New,
        "MATCH" => OrderStatus::Filled,
        "CANCELLATION" => OrderStatus::Canceled,
        "UPDATE" => OrderStatus::PartiallyFilled,
        _ => OrderStatus::New,
    }
}

/// Status of an order from everything its event says.
///
/// The event `type` alone cannot tell a partial fill from a complete one
/// (both arrive as `UPDATE`), so the matched size decides: an order with
/// nothing left to fill is `Filled`. A cancellation wins over any fill, the
/// `filled` field still carrying what matched before it.
fn order_status(kind: &str, status: &str, matched: f64, original: f64) -> OrderStatus {
    let cancelled =
        kind.eq_ignore_ascii_case("CANCELLATION") || status.eq_ignore_ascii_case("CANCELED");
    if cancelled {
        return OrderStatus::Canceled;
    }
    if original > 0.0 && matched >= original - 1e-9 {
        return OrderStatus::Filled;
    }
    if matched > 0.0 {
        return OrderStatus::PartiallyFilled;
    }
    parse_order_type(kind)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{ExchangeName, OrderStatus, Side, UserEvent};

    fn parser() -> PolymarketMessageParser {
        PolymarketMessageParser::new()
    }

    #[test]
    fn ignores_unknown_event_type() {
        assert!(
            parser()
                .parse_message(r#"[{"event_type":"tick_size_change"}]"#)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn parses_last_trade_price() {
        let raw = r#"[{
            "asset_id": "114122071509644379678018727908709560226618148003371446110114509806601493071694",
            "event_type": "last_trade_price",
            "fee_rate_bps": "0",
            "market": "0x6a67b9d828d53862160e470329ffea5246f338ecfffdf2cab45211ec578b0347",
            "price": "0.456",
            "side": "BUY",
            "size": "219.217767",
            "timestamp": "1750428146322"
        }]"#;

        let msgs = parser().parse_message(raw).unwrap();
        assert_eq!(msgs.len(), 1);
        let StreamMessage::LastTradePrice(trade) = &msgs[0] else {
            panic!("expected LastTradePrice, got {:?}", msgs[0]);
        };
        assert_eq!(
            trade.symbol,
            "114122071509644379678018727908709560226618148003371446110114509806601493071694"
        );
        assert!((trade.price - 0.456).abs() < 1e-9);
        assert!((trade.size - 219.217767).abs() < 1e-6);
        assert_eq!(trade.side, "BUY");
        assert_eq!(trade.fee_rate_bps, 0.0);
        assert_eq!(trade.exchange, ExchangeName::Polymarket);
    }

    #[test]
    fn handles_empty_ack() {
        assert!(parser().parse_message("[]").unwrap().is_empty());
    }

    #[test]
    fn parses_order_placement_real_wire() {
        let raw = r#"[{
            "asset_id": "52114319501245915516055106046884209969926127482827954674443846427813813222426",
            "associate_trades": null,
            "event_type": "order",
            "id": "0xff354cd7ca7539dfa9c28d90943ab5779a4eac34b9b37a757d7b32bdfb11790b",
            "market": "0xbd31dc8a20211944f6b70f31557f1001557b59905b7738480ca09bd4532f84af",
            "order_owner": "9180014b-33c8-9240-a14b-bdca11c0a465",
            "original_size": "10",
            "outcome": "YES",
            "owner": "9180014b-33c8-9240-a14b-bdca11c0a465",
            "price": "0.57",
            "side": "SELL",
            "size_matched": "0",
            "timestamp": "1672290687",
            "type": "PLACEMENT"
        }]"#;

        let msgs = parser().parse_message(raw).unwrap();
        assert_eq!(msgs.len(), 1);
        let StreamMessage::UserEvent(UserEvent::OrderUpdate {
            exchange_oid,
            symbol,
            side,
            px,
            qty,
            filled,
            status,
            ..
        }) = &msgs[0]
        else {
            panic!("expected UserEvent::OrderUpdate")
        };

        assert_eq!(
            exchange_oid,
            "0xff354cd7ca7539dfa9c28d90943ab5779a4eac34b9b37a757d7b32bdfb11790b"
        );
        assert_eq!(
            symbol,
            "52114319501245915516055106046884209969926127482827954674443846427813813222426"
        );
        assert_eq!(*side, Side::Sell);
        assert!((px - 0.57).abs() < 1e-9);
        assert_eq!(*qty, 10.0);
        assert_eq!(*filled, 0.0); // no fills yet — PLACEMENT
        assert_eq!(*status, OrderStatus::New);
    }

    #[test]
    fn parses_trade_real_wire() {
        let raw = r#"[{
            "asset_id": "52114319501245915516055106046884209969926127482827954674443846427813813222426",
            "event_type": "trade",
            "id": "28c4d2eb-bbea-40e7-a9f0-b2fdb56b2c2e",
            "last_update": "1672290701",
            "maker_orders": [{
                "asset_id": "52114319501245915516055106046884209969926127482827954674443846427813813222426",
                "matched_amount": "10",
                "order_id": "0xff354cd7ca7539dfa9c28d90943ab5779a4eac34b9b37a757d7b32bdfb11790b",
                "outcome": "YES",
                "owner": "9180014b-33c8-9240-a14b-bdca11c0a465",
                "price": "0.57"
            }],
            "market": "0xbd31dc8a20211944f6b70f31557f1001557b59905b7738480ca09bd4532f84af",
            "matchtime": "1672290701",
            "outcome": "YES",
            "owner": "9180014b-33c8-9240-a14b-bdca11c0a465",
            "price": "0.57",
            "side": "BUY",
            "size": "10",
            "status": "MATCHED",
            "taker_order_id": "0x06bc63e346ed4ceddce9efd6b3af37c8f8f440c92fe7da6b2d0f9e4ccbc50c42",
            "timestamp": "1672290701",
            "trade_owner": "9180014b-33c8-9240-a14b-bdca11c0a465",
            "type": "TRADE"
        }]"#;

        let msgs = parser().parse_message(raw).unwrap();
        assert_eq!(msgs.len(), 1);
        let StreamMessage::UserEvent(UserEvent::Fill {
            exchange_oid,
            trade_id,
            taker_oid,
            symbol,
            side,
            px,
            qty,
            ..
        }) = &msgs[0]
        else {
            panic!("expected UserEvent::Fill")
        };

        // Polymarket trade events don't expose an order id — `exchange_oid`
        // is None and the trade UUID lives in `trade_id`.
        assert_eq!(exchange_oid.as_deref(), None);
        assert_eq!(
            trade_id.as_deref(),
            Some("28c4d2eb-bbea-40e7-a9f0-b2fdb56b2c2e"),
        );
        assert_eq!(
            taker_oid.as_deref(),
            Some("0x06bc63e346ed4ceddce9efd6b3af37c8f8f440c92fe7da6b2d0f9e4ccbc50c42"),
        ); // taker_order_id
        assert_eq!(
            symbol,
            "52114319501245915516055106046884209969926127482827954674443846427813813222426"
        );
        assert_eq!(*side, Side::Buy);
        assert!((px - 0.57).abs() < 1e-9);
        assert_eq!(*qty, 10.0);
    }

    #[test]
    fn ping_pong_market_channel_silent() {
        // Market channel: no application-level keepalive — build_ping falls
        // back to a WS-protocol `Ping` frame.
        let p = parser();
        assert!(matches!(p.build_ping(), Message::Ping(_)));
        // pong recogniser still works for completeness.
        assert!(p.is_pong(&Message::Text("PONG".into())));
        assert!(p.is_pong(&Message::Text("pong".into())));
        assert!(!p.is_ping(&Message::Text("PING".into())));
    }

    #[test]
    fn ping_pong_user_channel_sends_text_ping() {
        // User channel: must send literal text "PING" every ~50s.
        let p = PolymarketMessageParser::for_user();
        assert_eq!(p.build_ping(), Message::Text("PING".into()));
        assert!(p.is_pong(&Message::Text("PONG".into())));
        assert!(p.is_pong(&Message::Text("pong".into())));
    }
    /// One `order` event as captured from the user channel on 2026-12-07,
    /// with `type`, `status` and `size_matched` substituted.
    fn order_event(kind: &str, status: &str, matched: &str) -> String {
        format!(
            r#"[{{"id":"0x6873bdfbe35dcbf2d6fe65a581a23bebdce5dcddbb8328349798d66bb6947006",
            "owner":"00000000-0000-0000-0000-000000000000",
            "market":"0x010f6f452b761a0a8eeac4a25c7c44dde1000000000000000000000000000000",
            "asset_id":"479583513212768712145043592223984698816637811845441496723651099862365110272",
            "side":"BUY","order_owner":"00000000-0000-0000-0000-000000000000",
            "original_size":"5","size_matched":"{matched}","price":"0.01",
            "associate_trades":[],"outcome":"Up","type":"{kind}",
            "created_at":"1796580324","expiration":"0","order_type":"GTC",
            "status":"{status}","maker_address":"0x0000000000000000000000000000000000000000",
            "timestamp":"1796580325511","event_type":"order"}}]"#
        )
    }

    fn status_of(raw: &str) -> (OrderStatus, f64, i64) {
        let msgs = parser().parse_message(raw).unwrap();
        let StreamMessage::UserEvent(UserEvent::OrderUpdate {
            status,
            filled,
            ex_timestamp,
            ..
        }) = &msgs[0]
        else {
            panic!("expected UserEvent::OrderUpdate")
        };
        (*status, *filled, *ex_timestamp)
    }

    #[test]
    fn order_event_timestamp_is_milliseconds_on_the_current_wire() {
        let (status, _, ts) = status_of(&order_event("PLACEMENT", "LIVE", "0"));
        assert_eq!(status, OrderStatus::New);
        assert_eq!(ts, 1_796_580_325_511_000_000);
    }

    #[test]
    fn order_status_follows_the_matched_size_not_just_the_event_type() {
        let s = |kind, status, matched| status_of(&order_event(kind, status, matched)).0;
        assert_eq!(s("CANCELLATION", "CANCELED", "0"), OrderStatus::Canceled);
        // An update that leaves nothing to fill is a complete fill.
        assert_eq!(s("UPDATE", "MATCHED", "5"), OrderStatus::Filled);
        assert_eq!(s("UPDATE", "LIVE", "2"), OrderStatus::PartiallyFilled);
        // Cancelled after a partial fill: cancelled, with the fill kept.
        let (status, filled, _) = status_of(&order_event("CANCELLATION", "CANCELED", "2"));
        assert_eq!((status, filled), (OrderStatus::Canceled, 2.0));
        // A resting order that was partly matched when placed.
        assert_eq!(s("PLACEMENT", "LIVE", "1"), OrderStatus::PartiallyFilled);
    }
}
