/// Builder for Kalshi market-data subscription messages.
///
/// Per Kalshi docs: one subscribe command lists channels separately from the
/// market tickers in `market_tickers`. The resulting JSON is sent as a single
/// text frame on connect.
///
/// # Example
/// ```
/// use orderbook::KalshiSubMsgBuilder;
/// let msg = KalshiSubMsgBuilder::new()
///     .with_orderbook_channel()
///     .with_ticker("FED-23DEC-T3.00")
///     .build();
/// // {"id":1,"cmd":"subscribe","params":{"channels":["orderbook_delta"],"market_tickers":["FED-23DEC-T3.00"]}}
/// ```
pub struct KalshiSubMsgBuilder {
    channels: Vec<String>,
    tickers: Vec<String>,
    /// Subscription ID sent with the command (Kalshi echoes it in the ack).
    cmd_id: u64,
}

impl KalshiSubMsgBuilder {
    pub fn new() -> Self {
        Self {
            channels: Vec::new(),
            tickers: Vec::new(),
            cmd_id: 1,
        }
    }

    /// Add Kalshi's orderbook snapshot/delta channel.
    pub fn with_orderbook_channel(mut self) -> Self {
        self.channels.push("orderbook_delta".to_string());
        self
    }

    /// Add Kalshi's immediate public-trade channel.
    pub fn with_trade_channel(mut self) -> Self {
        self.channels.push("trade".to_string());
        self
    }

    /// Add Kalshi's private order-lifecycle channel (`user_orders`).
    /// Without tickers the subscription is account-wide.
    pub fn with_user_orders_channel(mut self) -> Self {
        self.channels.push("user_orders".to_string());
        self
    }

    /// Add Kalshi's private fills channel (`fill`).
    /// Without tickers the subscription is account-wide.
    pub fn with_user_fills_channel(mut self) -> Self {
        self.channels.push("fill".to_string());
        self
    }

    /// Add a single market ticker (e.g. `"FED-23DEC-T3.00"`).
    pub fn with_ticker(mut self, ticker: &str) -> Self {
        self.tickers.push(ticker.to_string());
        self
    }

    /// Add multiple market tickers at once.
    pub fn with_tickers(mut self, tickers: &[&str]) -> Self {
        for t in tickers {
            self.tickers.push(t.to_string());
        }
        self
    }

    pub fn build(self) -> String {
        // `market_tickers` is omitted when no ticker was added: for the
        // private user channels an absent filter means "the whole account",
        // whereas an empty array would subscribe to nothing.
        let mut params = serde_json::json!({ "channels": self.channels });
        if !self.tickers.is_empty() {
            params["market_tickers"] = serde_json::json!(self.tickers);
        }
        serde_json::json!({
            "id": self.cmd_id,
            "cmd": "subscribe",
            "params": params,
        })
        .to_string()
    }
}

impl Default for KalshiSubMsgBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Builder for Kalshi's authenticated CF Benchmarks value feed.
///
/// # Example
/// ```
/// use orderbook::KalshiCfBenchmarksSubMsgBuilder;
/// let msg = KalshiCfBenchmarksSubMsgBuilder::new()
///     .with_indices(&["BRTI", "ETHUSD_RTI"])
///     .build();
/// // {"id":1,"cmd":"subscribe","params":{"channels":["cfbenchmarks_value"],"index_ids":["BRTI","ETHUSD_RTI"]}}
/// ```
pub struct KalshiCfBenchmarksSubMsgBuilder {
    index_ids: Vec<String>,
    cmd_id: u64,
}

impl KalshiCfBenchmarksSubMsgBuilder {
    pub fn new() -> Self {
        Self {
            index_ids: Vec::new(),
            cmd_id: 1,
        }
    }

    /// Add one CF Benchmarks index ID.
    pub fn with_index(mut self, index_id: &str) -> Self {
        self.index_ids.push(index_id.to_string());
        self
    }

    /// Add several CF Benchmarks index IDs.
    pub fn with_indices(mut self, index_ids: &[&str]) -> Self {
        self.index_ids
            .extend(index_ids.iter().map(|index_id| (*index_id).to_string()));
        self
    }

    pub fn build(self) -> String {
        serde_json::json!({
            "id": self.cmd_id,
            "cmd": "subscribe",
            "params": {
                "channels": ["cfbenchmarks_value"],
                "index_ids": self.index_ids,
            }
        })
        .to_string()
    }
}

impl Default for KalshiCfBenchmarksSubMsgBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{KalshiCfBenchmarksSubMsgBuilder, KalshiSubMsgBuilder};

    #[test]
    fn accumulates_orderbook_and_trade_channels() {
        let msg = KalshiSubMsgBuilder::new()
            .with_orderbook_channel()
            .with_trade_channel()
            .with_ticker("KXBTC15M-26JUL221200-00")
            .build();
        let value: serde_json::Value = serde_json::from_str(&msg).unwrap();

        assert_eq!(value["params"]["channels"][0], "orderbook_delta");
        assert_eq!(value["params"]["channels"][1], "trade");
        assert_eq!(
            value["params"]["market_tickers"][0],
            "KXBTC15M-26JUL221200-00"
        );
    }

    #[test]
    fn user_channels_omit_market_tickers_when_account_wide() {
        let msg = KalshiSubMsgBuilder::new()
            .with_user_orders_channel()
            .with_user_fills_channel()
            .build();
        let value: serde_json::Value = serde_json::from_str(&msg).unwrap();

        assert_eq!(value["cmd"], "subscribe");
        assert_eq!(value["params"]["channels"][0], "user_orders");
        assert_eq!(value["params"]["channels"][1], "fill");
        // Omitting the filter subscribes account-wide; an empty array would not.
        assert!(value["params"].get("market_tickers").is_none());
    }

    #[test]
    fn builds_cfbenchmarks_subscription_for_brti_and_eth_rti() {
        let msg = KalshiCfBenchmarksSubMsgBuilder::new()
            .with_indices(&["BRTI", "ETHUSD_RTI"])
            .build();
        let value: serde_json::Value = serde_json::from_str(&msg).unwrap();

        assert_eq!(value["id"], 1);
        assert_eq!(value["cmd"], "subscribe");
        assert_eq!(value["params"]["channels"][0], "cfbenchmarks_value");
        assert_eq!(value["params"]["index_ids"][0], "BRTI");
        assert_eq!(value["params"]["index_ids"][1], "ETHUSD_RTI");
        assert!(value["params"].get("market_tickers").is_none());
    }
}
