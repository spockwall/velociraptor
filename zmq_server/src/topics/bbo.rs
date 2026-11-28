use super::Topic;
use protocol::BookTicker;
use tracing::error;

/// ZMQ topic for a real-time best bid/ask update.
///
/// Topic format: `"{exchange}_bbo:{symbol}"` — e.g. `"binance_spot_bbo:btcusdt"`.
/// The suffix sits on the exchange part so the topic does not start with
/// `"{exchange}:{symbol}"`; ZeroMQ matches subscriptions by prefix, and a
/// `"{exchange}:{symbol}:bbo"` topic would reach every depth subscriber.
///
/// Published on `MARKET_DATA_SOCKET` for every update, with no subscribe
/// handshake (same as last-trade topics).
pub struct BookTickerTopic<'a>(pub &'a BookTicker);

impl Topic for BookTickerTopic<'_> {
    fn topic(&self) -> String {
        format!("{}_bbo:{}", self.0.exchange, self.0.symbol)
    }

    fn encode(&self) -> Option<Vec<u8>> {
        match rmp_serde::to_vec_named(self.0) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                error!("BookTickerTopic encode error: {e}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::ExchangeName;

    #[test]
    fn topic_does_not_share_a_prefix_with_depth_or_trade_topics() {
        let t = BookTicker {
            exchange: ExchangeName::BinanceSpot,
            symbol: "btcusdt".into(),
            sequence: 42,
            ex_timestamp: 0,
            recv_timestamp: 1,
            best_bid: (100.0, 1.0),
            best_ask: (100.1, 2.0),
        };
        let (topic, bytes) = BookTickerTopic(&t).frame().unwrap();
        assert_eq!(topic, "binance_spot_bbo:btcusdt");
        assert!(!topic.starts_with("binance_spot:"));
        let back: BookTicker = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(back, t);
    }
}
