//! Kalshi rolling-window plumbing.
//!
//! Kalshi 15-min markets roll over on UTC :00/:15/:30/:45 boundaries. Unlike
//! Polymarket there's no up/down split — each window has a single ticker —
//! so the forward hook has no per-frame side gate.
//!
//! See [`super::rolling`] for the lifecycle-shape docstring shared with Polymarket.

use libs::configs::KalshiMarketConfig;
use libs::credentials::KalshiCredentials;
use libs::endpoints::kalshi::kalshi;
use libs::protocol::{ExchangeName, OrderbookSnapshot};
use libs::redis_client::{keys::RedisKey, RedisHandle};
use orderbook::connection::{ClientConfig, ClientTrait};
use orderbook::exchanges::kalshi::{
    run_rolling_scheduler as kalshi_rolling, KalshiClient, KalshiSubMsgBuilder,
    WindowTask as KalshiWindowTask,
};
use orderbook::types::stream::StreamMessage;
use orderbook::{StreamEngine, StreamEngineBus, StreamSystem, StreamSystemConfig};
use stream_engine::SystemControl;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

/// Spawn one rolling-window scheduler per enabled Kalshi series.
/// Returns an empty vec and logs a warning if credentials are missing.
///
/// `redis` (optional) is used to persist the ticker → label mapping so the
/// HTTP backend can render readable titles, and to write per-window snapshots
/// to `ob:kalshi:{series}` (stable across ticker rollover).
pub fn spawn_kalshi_schedulers(
    markets: &[KalshiMarketConfig],
    depth: usize,
    credentials_path: &str,
    redis: Option<RedisHandle>,
    snapshot_cap: usize,
    trade_cap: usize,
    main_bus: Option<StreamEngineBus>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let enabled: Vec<_> = markets.iter().filter(|m| m.enable).cloned().collect();
    if enabled.is_empty() {
        return vec![];
    }

    let creds = match std::fs::metadata(credentials_path) {
        Ok(_) => KalshiCredentials::load(credentials_path),
        Err(_) => {
            warn!(
                path = credentials_path,
                "Kalshi credentials file not found — skipping Kalshi"
            );
            return vec![];
        }
    };

    // Kalshi 15-min windows are aligned on UTC :00/:15/:30/:45.
    const KALSHI_INTERVAL_SECS: u64 = 900;

    enabled
        .into_iter()
        .map(|market| {
            let creds = creds.clone();
            let redis = redis.clone();
            let main_bus = main_bus.clone();
            info!(series = %market.series, "Kalshi enabled");
            tokio::spawn(async move {
                let series = market.series.clone();
                kalshi_rolling(series.clone(), move |ticker| {
                    let series = series.clone();
                    let creds = creds.clone();
                    let redis = redis.clone();
                    let main_bus = main_bus.clone();
                    async move {
                        spawn_kalshi_window(
                            series,
                            ticker,
                            depth,
                            creds,
                            redis,
                            snapshot_cap,
                            trade_cap,
                            KALSHI_INTERVAL_SECS,
                            main_bus,
                        )
                        .await
                    }
                })
                .await;
            })
        })
        .collect()
}

async fn spawn_kalshi_window(
    series: String,
    ticker: String,
    depth: usize,
    creds: KalshiCredentials,
    redis: Option<RedisHandle>,
    snapshot_cap: usize,
    trade_cap: usize,
    interval_secs: u64,
    main_bus: Option<StreamEngineBus>,
) -> Option<KalshiWindowTask> {
    let conn_cfg = ClientConfig::new(ExchangeName::Kalshi)
        .set_ws_url(kalshi::ws::PUBLIC_STREAM)
        .set_subscription_message(
            KalshiSubMsgBuilder::new()
                .with_orderbook_channel()
                .with_trade_channel()
                .with_ticker(&ticker)
                .build(),
        )
        .set_api_credentials(creds.api_key, creds.secret, None);

    let mut cfg = StreamSystemConfig::new();
    cfg.with_exchange(conn_cfg);
    cfg.set_snapshot_depth(depth);

    // Compute window_start by snapping `now` to the next 15-min boundary.
    // Pre-start runs ~10s before the current window closes, so `now` is
    // still inside the previous window — adding +30s lands us safely in
    // the new window for the snap. window_start = the next :00/:15/:30/:45.
    let window_start: u64 = if interval_secs == 0 {
        0
    } else {
        let probe = libs::time::now_secs() + 30;
        (probe / interval_secs) * interval_secs
    };

    // Persist ticker → {series, ticker, window_start, interval_secs} for the backend.
    if let Some(r) = redis.clone() {
        let window_start_s = window_start.to_string();
        let interval_s = interval_secs.to_string();

        // Evict expired prior-window labels for this series. Active overlapping
        // windows clean themselves up via their own watchdog. See
        // `rolling::evict_stale_labels` for the "stale" predicate.
        let series_index = RedisKey::kalshi_series_tickers(&series);
        let now = libs::time::now_secs();
        let current_ticker = vec![ticker.clone()];
        super::rolling::evict_stale_labels(
            &r,
            &series_index,
            RedisKey::KALSHI_LABEL_INDEX,
            |id| RedisKey::kalshi_label(id),
            &current_ticker,
            now,
        )
        .await;

        // Defer label registration until the boundary. See
        // `rolling::spawn_deferred_label_registration` for the rationale.
        let entries = vec![super::rolling::LabelRegistration {
            label_key: RedisKey::kalshi_label(&ticker),
            member_id: ticker.clone(),
            fields: vec![
                ("series", series.clone()),
                ("ticker", ticker.clone()),
                ("window_start", window_start_s.clone()),
                ("interval_secs", interval_s.clone()),
            ],
        }];
        super::rolling::spawn_deferred_label_registration(
            r.clone(),
            RedisKey::KALSHI_LABEL_INDEX,
            series_index.clone(),
            entries,
            window_start,
        );
    }

    let control = SystemControl::new();
    let mut engine = StreamEngine::new(cfg.event_broadcast_capacity, depth);
    let series_for_log = series.clone();
    engine
        .hooks_mut()
        .on::<OrderbookSnapshot, _>(move |snap: &OrderbookSnapshot| {
            debug!(
                series = %series_for_log,
                symbol = %snap.symbol,
                seq = snap.sequence,
                bid = ?snap.best_bid,
                ask = ?snap.best_ask,
                "kalshi snapshot"
            );
        });

    // Forward per-window snapshots + trades onto the main engine bus so
    // ZmqServer publishes them on the STATIC topic `kalshi:{series}`, and
    // mirror to Redis under `(kalshi, series)` keys. See rolling::register_*
    // for the gate semantics and rolling::RollingHookCtx for the fields.
    if let Some(bus) = main_bus.clone() {
        super::rolling::register_kalshi_rolling_hooks(
            &mut engine,
            super::rolling::RollingHookCtx {
                bus,
                redis: redis.clone(),
                exchange: "kalshi",
                grouping_slug: series.clone(),
                full_slug: ticker.clone(),
                window_start,
                snapshot_cap,
                trade_cap,
            },
        );
    }

    // Note: no `attach_redis(&mut engine, ...)` here. The global hook
    // keys Redis by `snap.symbol` (= ticker), which would create a stale
    // entry per rolled-off ticker. The per-frame writes above key by
    // `series` instead.

    let system = StreamSystem::new(engine, cfg, control.clone()).ok()?;
    let ctrl = control.clone();
    let ticker_log = ticker.clone();

    // Watchdog: drop the label on shutdown. See rolling::spawn_label_watchdog.
    if let Some(r) = redis.clone() {
        super::rolling::spawn_label_watchdog(
            r,
            control.clone(),
            RedisKey::KALSHI_LABEL_INDEX,
            RedisKey::kalshi_series_tickers(&series),
            vec![ticker.clone()],
            |id| RedisKey::kalshi_label(id),
        );
    }

    let handle = tokio::spawn(async move {
        if let Err(e) = system.run().await {
            error!(ticker = %ticker_log, "Kalshi system error: {e}");
        }
        ctrl.shutdown();
    });

    Some(KalshiWindowTask::new(ticker, control, handle))
}

// ── Kalshi user channels ──────────────────────────────────────────────────────

/// Spawn a single persistent connection subscribed to Kalshi's private
/// `user_orders` + `fill` channels. Without a `market_tickers` filter the
/// subscription is account-wide — the server pushes order-lifecycle and fill
/// events for every market this account trades on.
///
/// Each `StreamMessage::UserEvent` is forwarded onto `engine_tx` so the main
/// `StreamEngine` re-broadcasts it as `StreamEvent::User`, which the
/// `ZmqServer` user PUB publishes on `user.kalshi.{kind}` topics and the
/// `attach_redis` hook mirrors into `events:fills` / `events:orders`.
///
/// `engine_tx` should be `system.message_sender()` from the main `StreamSystem`.
/// Returns the spawned task handle, or `None` if credentials are missing.
pub fn spawn_kalshi_user_channel(
    creds: KalshiCredentials,
    engine_tx: mpsc::UnboundedSender<StreamMessage>,
) -> Option<tokio::task::JoinHandle<()>> {
    if creds.api_key.is_empty() || creds.secret.is_empty() {
        warn!("Kalshi user channel: api_key/secret missing — skipping");
        return None;
    }

    info!("Kalshi user channel: supervisor starting (account-wide, no market filter)");

    // Outer supervisor — reconnects forever with exponential backoff. Same
    // rationale as the Polymarket user channel: the inner client's reconnect
    // loop is capped, but the user channel should live for the whole process
    // lifetime.
    const INITIAL_BACKOFF_SECS: u64 = 1;
    const MAX_BACKOFF_SECS: u64 = 60;
    const HEALTHY_RESET_SECS: u64 = 120;

    Some(tokio::spawn(async move {
        let mut backoff = INITIAL_BACKOFF_SECS;
        loop {
            let attempt_start = std::time::Instant::now();
            match run_user_channel_once(&creds, engine_tx.clone()).await {
                Ok(()) => info!("Kalshi user channel: inner client returned cleanly"),
                Err(e) => error!("Kalshi user channel: inner client exited: {e:?}"),
            }
            if attempt_start.elapsed().as_secs() > HEALTHY_RESET_SECS {
                backoff = INITIAL_BACKOFF_SECS;
            } else {
                backoff = (backoff * 2).min(MAX_BACKOFF_SECS);
            }
            warn!("Kalshi user channel: reconnecting in {}s", backoff);
            tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
        }
    }))
}

/// One full attempt at running the user channel until the inner
/// `KalshiClient` gives up. The forwarder task is aborted before returning,
/// so the next attempt starts with a fresh mpsc pair.
async fn run_user_channel_once(
    creds: &KalshiCredentials,
    engine_tx: mpsc::UnboundedSender<StreamMessage>,
) -> anyhow::Result<()> {
    // No `.with_ticker(...)` — omitting `market_tickers` subscribes the
    // whole account (an empty array would subscribe to nothing).
    let sub_json = KalshiSubMsgBuilder::new()
        .with_user_orders_channel()
        .with_user_fills_channel()
        .build();

    let cfg = ClientConfig::new(ExchangeName::Kalshi)
        .set_ws_url(kalshi::ws::PUBLIC_STREAM)
        .set_subscription_message(sub_json)
        .set_api_credentials(creds.api_key.clone(), creds.secret.clone(), None);

    let (tx, mut rx) = mpsc::unbounded_channel::<StreamMessage>();
    let control = SystemControl::new();

    let mut conn = KalshiClient::new(cfg, tx, control.clone(), true);
    let conn_ctrl = control.clone();
    let conn_task = tokio::spawn(async move {
        let res = conn.run().await;
        conn_ctrl.shutdown();
        res
    });

    let forwarder_engine_tx = engine_tx.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            match &msg {
                StreamMessage::UserEvent(_) => {
                    if let Err(e) = forwarder_engine_tx.send(msg) {
                        warn!("Kalshi user channel: engine tx closed, stopping forwarder: {e}");
                        break;
                    }
                }
                StreamMessage::Base(_) => {}
                _ => {} // user channels shouldn't emit orderbook frames; drop defensively
            }
        }
        debug!("Kalshi user-channel forwarder exiting");
    });

    info!("Kalshi user channel: subscribed (account-wide, no market filter)");

    let result: anyhow::Result<()> = match conn_task.await {
        Ok(inner) => inner.map_err(|e| anyhow::anyhow!("{e:?}")),
        Err(join_err) => Err(anyhow::anyhow!("user-channel task panicked: {join_err}")),
    };
    forwarder.abort();
    result
}
