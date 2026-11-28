//! Standalone orderbook recorder.
//!
//! Connects directly to exchanges (Binance, Coinbase, OKX, Hyperliquid, Kalshi,
//! Polymarket) and writes every orderbook snapshot and last-trade event to
//! disk via the `recorder` crate. Runs independently of `orderbook_server` —
//! no ZMQ involved.
//!
//! # Usage
//!
//! ```bash
//! cargo run --bin orderbook_recorder --release -- --config configs/dev/recorder.yaml or configs/prod/recorder.yaml
//! ```

use anyhow::Result;
use clap::Parser;
use configs::Config;
use connection::ClientConfig;
use logging::init_logging;
use msg::SystemControl;
use orderbook::exchanges::binance::BinanceSubMsgBuilder;
use orderbook::exchanges::coinbase::CoinbaseSubMsgBuilder;
use orderbook::exchanges::hyperliquid::HyperliquidSubMsgBuilder;
use orderbook::exchanges::okx::OkxSubMsgBuilder;
use orderbook::{StreamEngine, StreamSystem, StreamSystemConfig};
use protocol::{BookTicker, ExchangeName, LastTradePrice, OrderbookSnapshot};
use recorder::{RecorderEvent, RotationPolicy, StorageConfig, StorageWriter};
use tokio::sync::mpsc;
use tracing::{error, info};

#[derive(Parser, Debug)]
#[command(
    name = "orderbook_recorder",
    about = "Standalone recorder — streams market data from exchanges and writes to disk"
)]
struct Args {
    #[arg(long, env = "CONFIG_FILE", default_value = "configs/dev/recorder.yaml")]
    config: String,
}

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();
    let args = Args::parse();

    // Load config first so the `logging:` section can drive tracing setup.
    let cfg = Config::load(&args.config);
    let _guards = init_logging(
        "orderbook_recorder",
        std::path::Path::new(&cfg.logging.dir),
        &cfg.logging.level,
        cfg.logging.json,
    );

    if let Err(e) = run(&args.config, cfg).await {
        error!("Fatal: {e:#}");
        std::process::exit(1);
    }
}

async fn run(config_path: &str, cfg: Config) -> Result<()> {
    if !cfg.storage.enabled {
        anyhow::bail!("storage.enabled must be true in {config_path}");
    }

    // ── Static exchange subscriptions ─────────────────────────────────────────

    let mut system_cfg = StreamSystemConfig::new();
    system_cfg.set_snapshot_depth(cfg.storage.depth);

    let has_static = [
        cfg.binance.enabled && add_binance(&mut system_cfg, &cfg.binance.symbols),
        cfg.binance_spot.enabled
            && add_binance_spot(
                &mut system_cfg,
                &cfg.binance_spot.symbols,
                cfg.binance_spot.book_ticker,
            ),
        cfg.coinbase.enabled && add_coinbase(&mut system_cfg, &cfg.coinbase.symbols),
        cfg.okx.enabled && add_okx(&mut system_cfg, &cfg.okx.symbols),
        cfg.hyperliquid.enabled && add_hyperliquid(&mut system_cfg, &cfg.hyperliquid.coins),
    ]
    .iter()
    .any(|&v| v);

    // ── Engine + storage hooks ────────────────────────────────────────────────

    let storage_config = build_storage_config(&cfg);
    let mut engine = StreamEngine::new(1024, cfg.storage.depth);
    let rec_rx = attach_storage_hooks(&mut engine, &storage_config);

    // ── StreamSystem ──────────────────────────────────────────────────────────

    if !has_static {
        // Need at least one exchange in the config to start the engine.
        system_cfg.with_exchange(
            ClientConfig::new(ExchangeName::Binance).set_subscription_message(String::new()),
        );
    } else {
        system_cfg.validate()?;
    }

    let ctrl = SystemControl::new();
    let mut system = StreamSystem::new(engine, system_cfg, ctrl.clone())?;

    // ── Storage writer task ───────────────────────────────────────────────────

    system.attach_handle(StorageWriter::new(storage_config).start(rec_rx));

    // ── Run until Ctrl-C ──────────────────────────────────────────────────────

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            info!("Ctrl-C received, shutting down");
            ctrl.shutdown();
        }
        result = system.run() => { result?; }
    }

    Ok(())
}

// ── Storage helpers ───────────────────────────────────────────────────────────

fn build_storage_config(cfg: &Config) -> StorageConfig {
    let rotation = match cfg.storage.rotation.as_str() {
        "none" => RotationPolicy::None,
        _ => RotationPolicy::Daily,
    };
    let zstd_level = match cfg.storage.zstd_level {
        0 => None,
        l => Some(l as i32),
    };
    StorageConfig {
        base_path: cfg.storage.base_path.clone().into(),
        depth: cfg.storage.depth,
        flush_interval_ms: cfg.storage.flush_interval,
        rotation,
        zstd_level,
    }
}

fn attach_storage_hooks(
    engine: &mut StreamEngine,
    storage_config: &StorageConfig,
) -> mpsc::UnboundedReceiver<RecorderEvent> {
    let (rec_tx, rec_rx) = mpsc::unbounded_channel::<RecorderEvent>();
    {
        let tx = rec_tx.clone();
        engine
            .hooks_mut()
            .on::<OrderbookSnapshot, _>(move |snap: &OrderbookSnapshot| {
                let _ = tx.send(RecorderEvent::Snapshot(snap.clone()));
            });
    }
    {
        let tx = rec_tx.clone();
        engine
            .hooks_mut()
            .on::<LastTradePrice, _>(move |trade: &LastTradePrice| {
                let _ = tx.send(RecorderEvent::Trade(trade.clone()));
            });
    }
    {
        let tx = rec_tx.clone();
        engine
            .hooks_mut()
            .on::<BookTicker, _>(move |ticker: &BookTicker| {
                let _ = tx.send(RecorderEvent::BookTicker(ticker.clone()));
            });
    }
    drop(rec_tx);

    info!(
        base_path = %storage_config.base_path.display(),
        depth = storage_config.depth,
        "Storage recorder enabled"
    );
    rec_rx
}

// ── Exchange registration ─────────────────────────────────────────────────────

fn add_binance(cfg: &mut StreamSystemConfig, symbols: &[String]) -> bool {
    if symbols.is_empty() {
        return false;
    }
    let refs: Vec<&str> = symbols.iter().map(String::as_str).collect();
    cfg.with_exchange(
        ClientConfig::new(ExchangeName::Binance).set_subscription_message(
            BinanceSubMsgBuilder::new()
                .with_orderbook_channel(&refs)
                .build(),
        ),
    );
    info!(symbols = ?symbols, "Binance enabled");
    true
}

fn add_binance_spot(cfg: &mut StreamSystemConfig, symbols: &[String], book_ticker: bool) -> bool {
    if symbols.is_empty() {
        return false;
    }
    let refs: Vec<&str> = symbols.iter().map(String::as_str).collect();
    let mut sub = BinanceSubMsgBuilder::new()
        .with_orderbook_channel(&refs)
        .with_trade_channel(&refs);
    if book_ticker {
        sub = sub.with_book_ticker_channel(&refs);
    }
    cfg.with_exchange(
        ClientConfig::new(ExchangeName::BinanceSpot).set_subscription_message(sub.build()),
    );
    info!(symbols = ?symbols, book_ticker, "Binance Spot enabled");
    true
}

fn add_coinbase(cfg: &mut StreamSystemConfig, symbols: &[String]) -> bool {
    if symbols.is_empty() {
        return false;
    }
    let refs: Vec<&str> = symbols.iter().map(String::as_str).collect();
    cfg.with_exchange(
        ClientConfig::new(ExchangeName::Coinbase).set_subscription_message(
            CoinbaseSubMsgBuilder::new()
                .with_product_ids(&refs)
                .with_orderbook_channel()
                .with_trade_channel()
                .build(),
        ),
    );
    info!(symbols = ?symbols, "Coinbase enabled");
    true
}

fn add_okx(cfg: &mut StreamSystemConfig, symbols: &[String]) -> bool {
    if symbols.is_empty() {
        return false;
    }
    let refs: Vec<&str> = symbols.iter().map(String::as_str).collect();
    cfg.with_exchange(
        ClientConfig::new(ExchangeName::Okx).set_subscription_message(
            OkxSubMsgBuilder::new()
                .with_orderbook_channel_multi(refs, "SPOT")
                .build(),
        ),
    );
    info!(symbols = ?symbols, "OKX enabled");
    true
}

fn add_hyperliquid(cfg: &mut StreamSystemConfig, coins: &[String]) -> bool {
    if coins.is_empty() {
        return false;
    }
    let refs: Vec<&str> = coins.iter().map(String::as_str).collect();
    cfg.with_exchange(
        ClientConfig::new(ExchangeName::Hyperliquid)
            .set_subscription_messages(HyperliquidSubMsgBuilder::new().with_coins(&refs).build()),
    );
    info!(coins = ?coins, "Hyperliquid enabled");
    true
}
