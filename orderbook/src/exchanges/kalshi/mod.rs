/// The WS upgrade-header adapter lives in the `connection` crate (the generic
/// client refreshes it on reconnect); re-exported so
/// `crate::exchanges::kalshi::auth::*` paths keep working.
pub mod client;
pub mod msg_parser;
pub mod scheduler;
pub mod subscription;
pub mod types;
pub mod utils;

pub use client::{KalshiCfBenchmarksClient, KalshiClient};
pub use connection::auth;
pub(crate) use msg_parser::{KalshiCfBenchmarksMessageParser, KalshiMessageParser};
pub use scheduler::{WindowTask, run_rolling_scheduler};
pub use subscription::{KalshiCfBenchmarksSubMsgBuilder, KalshiSubMsgBuilder};
pub use types::{
    KalshiCfBenchmarksAverage, KalshiCfBenchmarksMessage, KalshiCfBenchmarksSourceValue,
    KalshiCfBenchmarksValue,
};
pub use utils::{
    build_event_ticker, build_market_ticker, current_window_close, current_window_start,
    format_ticker_dt,
};
