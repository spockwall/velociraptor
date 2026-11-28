use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct BinanceConfig {
    pub enabled: bool,
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct BinanceSpotConfig {
    pub enabled: bool,
    pub symbols: Vec<String>,
    /// Also subscribe to `<symbol>@bookTicker` for every symbol (real-time
    /// best bid/ask). Off by default.
    pub book_ticker: bool,
}
