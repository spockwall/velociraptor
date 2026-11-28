use crate::exchanges::binance::types::{
    BinanceBookTicker, BinanceDepthData, BinanceSubscribeResponse, BinanceTradeEvent,
};
use crate::types::stream::StreamMessage;
use anyhow::Result;
use clock::now_ns;
use heartbeat::Beating;
use msg::MsgParserTrait;
use orderbook_core::{GenericOrder, OrderbookAction, OrderbookUpdate};
use protocol::{BookTicker, ExchangeName, LastTradePrice};
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info};

pub struct BinanceMessageParser {
    exchange_name: ExchangeName,
}

impl BinanceMessageParser {
    pub fn new() -> Self {
        Self {
            exchange_name: ExchangeName::Binance,
        }
    }

    pub fn with_exchange(exchange_name: ExchangeName) -> Self {
        Self { exchange_name }
    }

    fn parse_trade(&self, ev: BinanceTradeEvent) -> Option<StreamMessage> {
        let price: f64 = ev.price.parse().ok()?;
        let qty: f64 = ev.qty.parse().ok()?;
        // Binance trade events carry the execution time `T` (ms since epoch).
        let ex_timestamp = ev.trade_time * 1_000_000;
        // On Binance, `m = true` means the buyer was the maker, so the taker
        // (the side that crossed the book) was the seller.
        let side = if ev.buyer_is_maker { "SELL" } else { "BUY" }.to_string();
        Some(StreamMessage::LastTradePrice(LastTradePrice {
            exchange: self.exchange_name,
            symbol: ev.symbol.to_lowercase(),
            // Static exchange — no rolling window.
            full_slug: None,
            price,
            size: qty,
            side,
            fee_rate_bps: 0.0,
            market: String::new(),
            ex_timestamp,
            recv_timestamp: now_ns(),
            trade_id: Some(ev.trade_id.into()),
        }))
    }

    /// A message with an unparseable price or quantity is dropped whole — a
    /// defaulted `0.0` would be published as a real best price.
    fn parse_book_ticker(&self, ev: BinanceBookTicker) -> Option<StreamMessage> {
        let best_bid = (ev.bid_price.parse().ok()?, ev.bid_qty.parse().ok()?);
        let best_ask = (ev.ask_price.parse().ok()?, ev.ask_qty.parse().ok()?);
        Some(StreamMessage::BookTicker(BookTicker {
            exchange: self.exchange_name,
            symbol: ev.symbol.to_lowercase(),
            sequence: ev.update_id,
            // Spot `@bookTicker` carries no time (`T` absent → 0).
            ex_timestamp: ev.transaction_time * 1_000_000,
            recv_timestamp: now_ns(),
            best_bid,
            best_ask,
        }))
    }

    fn dispatch(&self, value: serde_json::Value, text: &str) -> Result<Vec<StreamMessage>> {
        // Book ticker: futures tags it `e == "bookTicker"`; spot sends no `e`
        // and is recognised by `b` being a price string (depth messages carry
        // `b`/`bids` as arrays).
        let event = value.get("e").and_then(|v| v.as_str());
        if event == Some("bookTicker")
            || (event.is_none() && value.get("b").is_some_and(|b| b.is_string()))
        {
            return match serde_json::from_value::<BinanceBookTicker>(value) {
                Ok(ev) => {
                    let msg = self.parse_book_ticker(ev);
                    if msg.is_none() {
                        error!("Binance bookTicker with unparseable level - {text}");
                    }
                    Ok(msg.into_iter().collect())
                }
                Err(e) => {
                    error!("Failed to parse Binance bookTicker: {e} - {text}");
                    Ok(vec![])
                }
            };
        }

        // Trade stream is the only event with `e == "trade"`. Everything else
        // (spot `@depth20@100ms` has no `e`; futures `@depth20@100ms` has
        // `e == "depthUpdate"`) is routed to the depth parser.
        if event == Some("trade") {
            return match serde_json::from_value::<BinanceTradeEvent>(value) {
                Ok(ev) => Ok(self.parse_trade(ev).into_iter().collect()),
                Err(e) => {
                    error!("Failed to parse Binance trade: {e} - {text}");
                    Ok(vec![])
                }
            };
        }
        match serde_json::from_value::<BinanceDepthData>(value) {
            Ok(msg) => Ok(self.parse_depth(msg).into_iter().collect()),
            Err(e) => {
                error!("Failed to parse Binance depth: {e} - {text}");
                Ok(vec![])
            }
        }
    }

    fn parse_depth(&self, msg: BinanceDepthData) -> Option<StreamMessage> {
        let symbol = msg.symbol.to_lowercase();
        // Futures `depthUpdate` carries `T` (transaction time, ms) — the time
        // the book change happened at the matching engine; the spot
        // partial-book stream does not, so `transaction_time` defaults to 0
        // there and we report no exchange timestamp.
        let ex_timestamp = if msg.transaction_time > 0 {
            msg.transaction_time * 1_000_000
        } else {
            0
        };
        let recv_timestamp = now_ns();

        let mut orders = Vec::with_capacity(msg.bids.len() + msg.asks.len());

        for ask in &msg.asks {
            let price: f64 = ask[0].parse().unwrap_or(0.0);
            let qty: f64 = ask[1].parse().unwrap_or(0.0);
            orders.push(GenericOrder {
                price,
                side: "Ask".to_string(),
                qty,
                symbol: symbol.clone(),
                ex_timestamp,
                recv_timestamp,
            });
        }

        for bid in &msg.bids {
            let price: f64 = bid[0].parse().unwrap_or(0.0);
            let qty: f64 = bid[1].parse().unwrap_or(0.0);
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
            return None;
        }

        Some(StreamMessage::OrderbookUpdate(OrderbookUpdate {
            action: OrderbookAction::Snapshot,
            orders,
            symbol,
            ex_timestamp,
            recv_timestamp,
            exchange: self.exchange_name,
        }))
    }
}

impl Default for BinanceMessageParser {
    fn default() -> Self {
        Self::new()
    }
}

impl MsgParserTrait for BinanceMessageParser {
    type Msg = StreamMessage;

    fn parse_message(&self, text: &str) -> Result<Vec<StreamMessage>> {
        // Subscription confirmation: {"result":null,"id":1}
        if let Ok(resp) = serde_json::from_str::<BinanceSubscribeResponse>(text) {
            if resp.id.is_some() && resp.result.is_none() {
                info!("Binance subscription confirmed");
                return Ok(vec![]);
            }
        }

        let value: serde_json::Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                error!("Failed to parse Binance JSON: {e} - {text}");
                return Ok(vec![]);
            }
        };

        // Combined-stream wrapper (spot uses `/stream` endpoint):
        // {"stream":"btcusdt@depth20@100ms","data":{...}}
        // The inner `data` for `@depth20` omits the symbol — recover it from the
        // stream name and inject before dispatching.
        if let (Some(stream), Some(data)) = (value.get("stream"), value.get("data")) {
            if let (Some(stream_s), Some(_)) = (stream.as_str(), data.as_object()) {
                let symbol = stream_s.split('@').next().unwrap_or("").to_string();
                let mut inner = data.clone();
                if !symbol.is_empty() {
                    if let Some(obj) = inner.as_object_mut() {
                        obj.entry("s".to_string())
                            .or_insert_with(|| serde_json::Value::String(symbol.to_uppercase()));
                    }
                }
                return self.dispatch(inner, text);
            }
        }

        self.dispatch(value, text)
    }
}

/// Binance uses protocol-level WebSocket ping frames — no application-level
/// keepalive.
impl Beating for BinanceMessageParser {
    fn build_ping(&self) -> Message {
        Message::Ping(Vec::new().into())
    }

    fn is_pong(&self, msg: &Message) -> bool {
        matches!(msg, Message::Pong(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trade_as_last_trade_price() {
        let parser = BinanceMessageParser::with_exchange(ExchangeName::BinanceSpot);
        let raw = r#"{"e":"trade","E":1700000000123,"s":"BTCUSDT","t":12345,"p":"50000.10","q":"0.5","T":1700000000100,"m":false,"M":true}"#;
        let msgs = parser.parse_message(raw).expect("parse ok");
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            StreamMessage::LastTradePrice(t) => {
                assert_eq!(t.exchange, ExchangeName::BinanceSpot);
                assert_eq!(t.symbol, "btcusdt");
                assert_eq!(t.price, 50000.10);
                assert_eq!(t.size, 0.5);
                assert_eq!(t.side, "BUY");
                assert_eq!(t.trade_id, Some(protocol::TradeId::Numeric(12345)));
            }
            other => panic!("expected LastTradePrice, got {other:?}"),
        }
    }

    #[test]
    fn parses_depth_snapshot() {
        let parser = BinanceMessageParser::with_exchange(ExchangeName::BinanceSpot);
        let raw = r#"{"s":"BTCUSDT","b":[["49999.0","1.5"]],"a":[["50001.0","2.0"]]}"#;
        let msgs = parser.parse_message(raw).expect("parse ok");
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            StreamMessage::OrderbookUpdate(u) => {
                assert_eq!(u.symbol, "btcusdt");
                assert_eq!(u.orders.len(), 2);
            }
            other => panic!("expected OrderbookUpdate, got {other:?}"),
        }
    }

    #[test]
    fn parses_spot_combined_depth_envelope() {
        let parser = BinanceMessageParser::with_exchange(ExchangeName::BinanceSpot);
        let raw = r#"{"stream":"ethusdt@depth20@100ms","data":{"lastUpdateId":1,"bids":[["2319.26","109.02"]],"asks":[["2319.27","5.87"]]}}"#;
        let msgs = parser.parse_message(raw).expect("parse ok");
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            StreamMessage::OrderbookUpdate(u) => {
                assert_eq!(u.symbol, "ethusdt");
                assert_eq!(u.orders.len(), 2);
            }
            other => panic!("expected OrderbookUpdate, got {other:?}"),
        }
    }

    #[test]
    fn parses_spot_combined_trade_envelope() {
        let parser = BinanceMessageParser::with_exchange(ExchangeName::BinanceSpot);
        let raw = r#"{"stream":"btcusdt@trade","data":{"e":"trade","E":1700000000123,"s":"BTCUSDT","t":12345,"p":"50000.10","q":"0.5","T":1700000000100,"m":true,"M":true}}"#;
        let msgs = parser.parse_message(raw).expect("parse ok");
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            StreamMessage::LastTradePrice(t) => {
                assert_eq!(t.symbol, "btcusdt");
                assert_eq!(t.side, "SELL");
            }
            other => panic!("expected LastTradePrice, got {other:?}"),
        }
    }

    #[test]
    fn ignores_subscription_ack() {
        let parser = BinanceMessageParser::new();
        let msgs = parser
            .parse_message(r#"{"result":null,"id":1}"#)
            .expect("parse ok");
        assert!(msgs.is_empty());
    }

    #[test]
    fn parses_spot_book_ticker_from_combined_stream() {
        let parser = BinanceMessageParser::with_exchange(ExchangeName::BinanceSpot);
        let text = r#"{"stream":"btcusdt@bookTicker","data":{"u":400900217,"s":"BTCUSDT","b":"97000.10","B":"1.5","a":"97000.20","A":"0.25"}}"#;
        let msgs = parser.parse_message(text).unwrap();
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            StreamMessage::BookTicker(t) => {
                assert_eq!(t.exchange, ExchangeName::BinanceSpot);
                assert_eq!(t.symbol, "btcusdt");
                assert_eq!(t.sequence, 400900217);
                assert_eq!(t.ex_timestamp, 0);
                assert!(t.recv_timestamp > 0);
                assert_eq!(t.best_bid, (97000.10, 1.5));
                assert_eq!(t.best_ask, (97000.20, 0.25));
            }
            other => panic!("expected BookTicker, got {other:?}"),
        }
    }

    #[test]
    fn book_ticker_with_bad_price_is_dropped() {
        let parser = BinanceMessageParser::with_exchange(ExchangeName::BinanceSpot);
        let text = r#"{"u":1,"s":"BTCUSDT","b":"oops","B":"1.5","a":"97000.20","A":"0.25"}"#;
        assert!(parser.parse_message(text).unwrap().is_empty());
    }

    #[test]
    fn depth_messages_are_not_mistaken_for_book_ticker() {
        let parser = BinanceMessageParser::with_exchange(ExchangeName::BinanceSpot);
        let spot = r#"{"stream":"btcusdt@depth20@100ms","data":{"lastUpdateId":7,"bids":[["1.0","2.0"]],"asks":[["1.1","3.0"]]}}"#;
        assert!(matches!(
            parser.parse_message(spot).unwrap()[0],
            StreamMessage::OrderbookUpdate(_)
        ));
        let fut = BinanceMessageParser::new();
        let futures = r#"{"e":"depthUpdate","E":1,"T":2,"s":"BTCUSDT","U":1,"u":2,"pu":0,"b":[["1.0","2.0"]],"a":[["1.1","3.0"]]}"#;
        assert!(matches!(
            fut.parse_message(futures).unwrap()[0],
            StreamMessage::OrderbookUpdate(_)
        ));
    }
}
