//! The generic Redis-write hook used by the **main** `StreamEngine`.
//!
//! This hook keys Redis writes by `snap.symbol`, which is the right thing
//! ONLY for static exchanges where the symbol IS the stable identifier
//! (`btcusdt`, `BTC-USDT`, `BTC`, …). For rolling markets (Polymarket Up/Down,
//! Kalshi 15-min) the per-window engine MUST NOT use this attacher — its
//! `snap.symbol` is the per-window `asset_id` / `ticker`, which would create
//! one stale Redis entry per rolled-off window. Rolling markets write Redis
//! from their own per-window forward hooks (see [`super::rolling`]) keyed by
//! the stable `base_slug` / `series` instead.
use orderbook::StreamEngine;
use protocol::{Bba, BookTicker, BookTickerLatest, LastTradePrice, OrderbookSnapshot, UserEvent};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use redis_client::{
    keys::{Events, RedisKey},
    RedisHandle,
};
use tracing::info;

/// How often the latest best bid/ask per symbol is written to Redis.
const BBO_FLUSH_INTERVAL: Duration = Duration::from_millis(100);
/// TTL on `bbo:` keys. Binance sends nothing while the top of book is
/// unchanged (observed up to tens of seconds), so this is well above that.
const BBO_TTL_SECS: u64 = 120;

/// Register engine hooks that write market and account state to Redis.
///
/// - Latest snapshot: `SET ob:{exchange}:{symbol}` (overwritten each tick)
/// - Latest BBA:      `SET bba:{exchange}:{symbol}` (overwritten each tick)
/// - Recent snapshots: `LPUSH snapshots:{exchange}:{symbol}`, capped at `snapshot_cap`
/// - Recent trades:    `LPUSH trades:{exchange}:{symbol}`, capped at `trade_cap`
/// - Event lists:      `LPUSH events:fills`, `LPUSH events:orders`, capped at `event_list_cap`
///
/// - Latest best bid/ask: `SETEX bbo:{exchange}:{symbol}` — conflated; see below
///
/// Hooks fire synchronously — all Redis I/O is dispatched via `tokio::spawn`.
///
/// The book-ticker stream runs at hundreds of messages per second, so its hook
/// only overwrites an in-memory latest value; one task flushes changed symbols
/// to Redis every [`BBO_FLUSH_INTERVAL`]. Redis is a display surface here — the
/// complete stream is on ZMQ and in the recorder files.
pub fn attach_redis(
    engine: &mut StreamEngine,
    handle: RedisHandle,
    snapshot_cap: usize,
    trade_cap: usize,
) {
    // Orderbook snapshot hook
    {
        let h = handle.clone();
        engine.hooks_mut().on::<OrderbookSnapshot, _>(move |snap| {
            let exchange = snap.exchange.to_str().to_owned();
            let symbol = snap.symbol.clone();

            // Latest full snapshot (overwrite)
            if let Ok(ob_bytes) = rmp_serde::to_vec_named(snap) {
                let h2 = h.clone();
                let ex2 = exchange.clone();
                let sym2 = symbol.clone();
                let ob2 = ob_bytes.clone();
                tokio::spawn(async move { h2.set_orderbook(&ex2, &sym2, &ob2).await });

                // Recent snapshot list (capped)
                let h3 = h.clone();
                let ex3 = exchange.clone();
                let sym3 = symbol.clone();
                tokio::spawn(async move {
                    h3.lpush_capped(&RedisKey::snapshots(&ex3, &sym3), &ob_bytes, snapshot_cap)
                        .await;
                });
            }

            // Latest BBA (overwrite) — reuse BbaPayload from topics::bba
            if let Ok(bba_bytes) = rmp_serde::to_vec_named(&Bba::from(snap)) {
                let h2 = h.clone();
                let ex2 = exchange.clone();
                let sym2 = symbol.clone();
                tokio::spawn(async move { h2.set_bba(&ex2, &sym2, &bba_bytes).await });
            }
        });
    }

    // Book-ticker hook: latest-wins in memory, flushed by one task.
    {
        // (exchange, symbol) → (latest, dirty)
        type Latest = HashMap<(String, String), (BookTickerLatest, bool)>;
        let latest: Arc<Mutex<Latest>> = Arc::new(Mutex::new(HashMap::new()));

        let hook_latest = latest.clone();
        engine.hooks_mut().on::<BookTicker, _>(move |ticker| {
            let mut map = hook_latest.lock().unwrap();
            let key = (ticker.exchange.to_str().to_owned(), ticker.symbol.clone());
            match map.get_mut(&key) {
                Some((entry, dirty)) => {
                    entry.ticker = ticker.clone();
                    entry.msg_count += 1;
                    *dirty = true;
                }
                None => {
                    let entry = BookTickerLatest {
                        ticker: ticker.clone(),
                        msg_count: 1,
                    };
                    map.insert(key, (entry, true));
                }
            }
        });

        let h = handle.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(BBO_FLUSH_INTERVAL);
            loop {
                tick.tick().await;
                // Encode under the lock, write after releasing it.
                let pending: Vec<(String, String, Vec<u8>)> = {
                    let mut map = latest.lock().unwrap();
                    map.iter_mut()
                        .filter(|(_, (_, dirty))| *dirty)
                        .filter_map(|((ex, sym), (entry, dirty))| {
                            *dirty = false;
                            let bytes = rmp_serde::to_vec_named(entry).ok()?;
                            Some((ex.clone(), sym.clone(), bytes))
                        })
                        .collect()
                };
                for (ex, sym, bytes) in pending {
                    h.set_bbo(&ex, &sym, &bytes, BBO_TTL_SECS).await;
                }
            }
        });
    }

    // Last-trade hook
    {
        let h = handle.clone();
        engine.hooks_mut().on::<LastTradePrice, _>(move |trade| {
            let Ok(bytes) = rmp_serde::to_vec_named(trade) else {
                return;
            };
            let h2 = h.clone();
            let exchange = trade.exchange.to_str().to_owned();
            let symbol = trade.symbol.clone();
            tokio::spawn(async move {
                h2.lpush_capped(&RedisKey::trades(&exchange, &symbol), &bytes, trade_cap)
                    .await;
            });
        });
    }

    // User events hook
    {
        let h = handle.clone();
        engine.hooks_mut().on::<UserEvent, _>(move |ev| {
            let Ok(payload) = rmp_serde::to_vec_named(ev) else {
                return;
            };
            let h2 = h.clone();
            let ev = ev.clone();
            tokio::spawn(async move {
                match &ev {
                    UserEvent::Fill { .. } => {
                        h2.lpush_capped(Events::FILLS, &payload, h2.event_list_cap)
                            .await;
                    }
                    UserEvent::OrderUpdate { .. } => {
                        h2.lpush_capped(Events::ORDERS, &payload, h2.event_list_cap)
                            .await;
                    }
                }
            });
        });
    }

    info!("Redis integration enabled (snapshot_cap={snapshot_cap}, trade_cap={trade_cap})");
}
