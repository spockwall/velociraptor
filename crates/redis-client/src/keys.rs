//! Redis key schema. Keep all key construction here so the layout is
//! defined in exactly one place.
//!
pub struct RedisKey;
impl RedisKey {
    pub fn orderbook(exchange: &str, symbol: &str) -> String {
        format!("ob:{exchange}:{symbol}")
    }
    pub fn bba(exchange: &str, symbol: &str) -> String {
        format!("bba:{exchange}:{symbol}")
    }
    /// Latest real-time best bid/ask (`BookTickerLatest`): `bbo:{exchange}:{symbol}`.
    /// Written with a TTL, so it disappears when the feed stops.
    pub fn bbo(exchange: &str, symbol: &str) -> String {
        format!("bbo:{exchange}:{symbol}")
    }
    /// Capped list of recent orderbook snapshots: `snapshots:{exchange}:{symbol}`
    pub fn snapshots(exchange: &str, symbol: &str) -> String {
        format!("snapshots:{exchange}:{symbol}")
    }
    /// Capped list of recent last-trade events: `trades:{exchange}:{symbol}`
    pub fn trades(exchange: &str, symbol: &str) -> String {
        format!("trades:{exchange}:{symbol}")
    }

    pub fn orders_open(exchange: &str) -> String {
        format!("orders:open:{exchange}")
    }

    /// Per-asset label hash for Polymarket: `polymarket:label:{asset_id}`
    /// Stored as a Redis hash with fields: base_slug, full_slug, side, window_start
    pub fn polymarket_label(asset_id: &str) -> String {
        format!("polymarket:label:{asset_id}")
    }

    /// Set membership of all currently-labeled Polymarket asset_ids.
    pub const POLYMARKET_LABEL_INDEX: &'static str = "polymarket:label:index";

    /// Set of asset_ids belonging to the currently-active window for `base_slug`.
    /// Used to evict prior-window labels when a new window starts.
    pub fn polymarket_base_slug_assets(base_slug: &str) -> String {
        format!("polymarket:base:{base_slug}:assets")
    }

    /// Per-ticker label hash for Kalshi: `kalshi:label:{ticker}`
    /// Stored as a Redis hash with fields: series, ticker, window_start, window_close, interval_secs
    pub fn kalshi_label(ticker: &str) -> String {
        format!("kalshi:label:{ticker}")
    }

    /// Set membership of all currently-labeled Kalshi market tickers.
    pub const KALSHI_LABEL_INDEX: &'static str = "kalshi:label:index";

    /// Set of tickers belonging to the currently-active window for `series`.
    /// Used to evict prior-window labels when a new window starts.
    pub fn kalshi_series_tickers(series: &str) -> String {
        format!("kalshi:series:{series}:tickers")
    }
}

pub struct Events;
impl Events {
    pub const FILLS: &'static str = "events:fills";
    pub const ORDERS: &'static str = "events:orders";
    pub const LOG: &'static str = "events:log";
}

pub struct Engine;
impl Engine {
    pub const STATUS: &'static str = "engine:status";
    pub const PARAMS: &'static str = "engine:params";
}

/// Host system-monitor metrics, written by the backend's background sampler.
pub struct System;
impl System {
    /// Capped list of recent `MonitorStatus` samples (msgpack), newest first.
    /// Read by `GET /api/monitor/history` for the frontend line graph.
    pub const METRICS: &'static str = "system:metrics";

    /// Capped list of recent error-log entries (msgpack `LogEntry`), newest
    /// first. Written by the backend's error-log tailer, read by
    /// `GET /api/logs/errors` for the frontend.
    pub const ERROR_LOGS: &'static str = "system:error_logs";

    /// Hash of the tailer's per-service read cursor: field = service name,
    /// value = `"{YYYY-MM-DD}:{byte_offset}"`. Persists where each daily
    /// `.error.log` was last read to, so a backend restart resumes instead of
    /// re-emitting the whole file. The date component handles daily rotation.
    pub const ERROR_LOG_CURSORS: &'static str = "system:error_log_cursors";
}

/// Polymarket auto-redeem watchdog keys, written by the backend's redeem
/// watcher (`backend::routes::redeem::watch_loop`).
pub struct Redeem;
impl Redeem {
    /// Latest watcher status blob (JSON string): per-wallet redeemable /
    /// stuck positions plus the poll timestamp. Read by
    /// `GET /api/pm/redeem-status`.
    pub const STATUS: &'static str = "pm:redeem:status";

    /// Hash per watched wallet: field = position asset (token id), value =
    /// unix secs the position was first seen redeemable. Persisting the
    /// first-seen clock here means a backend restart doesn't reset the
    /// stuck timers.
    pub fn first_seen(wallet: &str) -> String {
        format!("pm:redeem:first_seen:{wallet}")
    }
}

pub struct Risk;
impl Risk {
    pub const CONFIG: &'static str = "risk:config";
    pub const KILL_SWITCH: &'static str = "risk:kill_switch";
}

/// Last-known target/strike price per market, written by `target_price_fetcher`.
/// Stored as a Redis hash with fields: `line`, `lower`, `upper`, `ts`, `slug_or_ticker`.
pub struct TargetPrice;
impl TargetPrice {
    pub fn polymarket(slug: &str) -> String {
        format!("target_price:polymarket:{slug}")
    }
    pub fn kalshi(ticker: &str) -> String {
        format!("target_price:kalshi:{ticker}")
    }
}

/// Executor control plane + audit stream keys.
pub struct Executor;
impl Executor {
    /// Append-only audit stream of `{request, response, synthetic}` entries.
    pub const LOG_STREAM: &'static str = "executor:log";
    /// Global kill-switch; when `"1"`, only Cancel actions are allowed.
    pub const KILL_SWITCH: &'static str = "executor:kill_switch";
    /// Pub/sub channel for sub-ms kill-switch propagation.
    pub const KILL_SWITCH_CHAN: &'static str = "executor:kill_switch_chan";
    /// Soft pause: blocks new places but does NOT cancel resting orders.
    pub const PAUSE: &'static str = "executor:pause";
    /// One-shot trigger: executor calls cancel_all on every client and DELs the key.
    pub const CANCEL_ALL: &'static str = "executor:cancel_all";
    /// One-shot trigger: executor re-reads its YAML config and swaps the
    /// active pretrade limits, then DELs the key.
    pub const RELOAD_CONFIG: &'static str = "executor:reload_config";
    /// Backend writes this every 5s; executor auto-engages local kill-switch
    /// if no update for 30s.
    pub const BACKEND_HEARTBEAT: &'static str = "executor:backend_heartbeat";

    /// Per-exchange kill-switch (e.g. `executor:kill_switch:kalshi`).
    pub fn kill_switch_exchange(exchange: &str) -> String {
        format!("executor:kill_switch:{exchange}")
    }
}

/// Redis pub/sub channel used for config hot-reload notifications.
pub const CONFIG_UPDATES_CHANNEL: &str = constants::REDIS_CONFIG_UPDATES_CHANNEL;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_formats() {
        assert_eq!(
            RedisKey::orderbook("polymarket", "TRUMP-2028"),
            "ob:polymarket:TRUMP-2028"
        );
        assert_eq!(RedisKey::bba("kalshi", "PRES-2028"), "bba:kalshi:PRES-2028");
        assert_eq!(
            RedisKey::orders_open("polymarket"),
            "orders:open:polymarket"
        );
        assert_eq!(Redeem::first_seen("0xabc"), "pm:redeem:first_seen:0xabc");
    }
}
