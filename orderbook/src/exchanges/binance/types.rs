use serde::{Deserialize, Serialize};

/// Partial book depth message — futures uses short field names with `s`,
/// spot uses long field names and omits the symbol entirely.
///
/// Futures (`fstream.binance.com/ws/<symbol>@depth20@100ms`):
/// `{"s":"BTCUSDT","b":[...],"a":[...]}`
///
/// Spot (`stream.binance.com/ws/<symbol>@depth20@100ms`):
/// `{"lastUpdateId":...,"bids":[...],"asks":[...]}` — no symbol field.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BinanceDepthData {
    #[serde(rename = "s", alias = "symbol", default)]
    pub symbol: String,
    /// Transaction time in ms (futures `depthUpdate` `T` field) — the moment
    /// the book change occurred at the matching engine. Absent on the spot
    /// `@depth20@100ms` partial-book stream (`{lastUpdateId,bids,asks}`),
    /// which carries no transaction time — `0` there.
    #[serde(rename = "T", default)]
    pub transaction_time: i64,
    #[serde(rename = "b", alias = "bids")]
    pub bids: Vec<[String; 2]>,
    #[serde(rename = "a", alias = "asks")]
    pub asks: Vec<[String; 2]>,
}
/// Subscription confirmation: {"result":null,"id":1}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BinanceSubscribeResponse {
    pub result: Option<serde_json::Value>,
    pub id: Option<u64>,
}

/// Best bid/ask update from the `<symbol>@bookTicker` stream.
///
/// Spot: `{"u":400900217,"s":"BNBUSDT","b":"25.35","B":"31.21","a":"25.36","A":"40.66"}`
/// — no event type and no time. Futures adds `"e":"bookTicker"` and a
/// transaction time `T` (ms).
#[derive(Clone, Debug, Deserialize)]
pub struct BinanceBookTicker {
    #[serde(rename = "u")]
    pub update_id: u64,
    #[serde(rename = "s")]
    pub symbol: String,
    #[serde(rename = "b")]
    pub bid_price: String,
    #[serde(rename = "B")]
    pub bid_qty: String,
    #[serde(rename = "a")]
    pub ask_price: String,
    #[serde(rename = "A")]
    pub ask_qty: String,
    #[serde(rename = "T", default)]
    pub transaction_time: i64,
}

/// Raw trade event from spot `<symbol>@trade` stream.
/// Reference: https://developers.binance.com/docs/binance-spot-api-docs/web-socket-streams#trade-streams
#[derive(Clone, Debug, Deserialize)]
pub struct BinanceTradeEvent {
    #[serde(rename = "e")]
    pub event_type: String, // "trade"
    #[serde(rename = "E")]
    pub event_time: i64, // ms
    #[serde(rename = "s")]
    pub symbol: String,
    #[serde(rename = "t")]
    pub trade_id: i64,
    #[serde(rename = "p")]
    pub price: String,
    #[serde(rename = "q")]
    pub qty: String,
    #[serde(rename = "T")]
    pub trade_time: i64, // ms
    #[serde(rename = "m")]
    pub buyer_is_maker: bool,
}
