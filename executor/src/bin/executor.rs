//! Executor binary entrypoint. Builds the `Executor` orchestrator, wires
//! the ZMQ gateway + redis-backed control thread + metrics server, runs
//! boot-time reconcile, then drains gracefully on SIGINT.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use configs::Config;
use credentials::PolymarketCredentials;
use endpoints::polymarket::polymarket as poly_ep;
use executor::control::{drain, run_watcher, ControlState, ShutdownState};
use executor::gateway::{ClientMap, Gateway, GatewayConfig};
use executor::ops::{ensure_owner_only, AuditSink, Metrics};
use executor::rest::kalshi::KalshiRestClient;
use executor::rest::polymarket::PolymarketRestClient;
use executor::rest::RestOrderClient;
use executor::{Executor, ExecutorBuild, ExecutorControlCallbacks};
use logging::init_logging;
use protocol::ExchangeName;
use redis_client::RedisHandle;
use tracing::{info, warn};

#[derive(Parser, Debug)]
#[command(name = "executor", about = "Velociraptor order executor")]
struct Args {
    /// Path to the unified YAML config (e.g. `configs/dev/config.yaml`).
    #[arg(long, env = "CONFIG_FILE", default_value = "configs/dev/config.yaml")]
    config: String,

    /// Path to the credentials file (must contain a `polymarket:` section).
    #[arg(
        long,
        env = "POLYMARKET_CREDENTIALS_FILE",
        default_value = "credentials/dev/polymarket.yaml"
    )]
    credentials: String,

    /// Path to the Kalshi credentials file (a `kalshi:` section). Kept separate
    /// from `--credentials` because Kalshi creds live in their own file. If the
    /// file/section is absent the Kalshi REST client is simply not built.
    #[arg(
        long,
        env = "KALSHI_CREDENTIALS_FILE",
        default_value = "credentials/dev/kalshi.yaml"
    )]
    kalshi_credentials: String,

    /// Skip the credentials file-mode check (useful in dev / docker).
    #[arg(long)]
    skip_chmod_check: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    let cfg = Config::load(&args.config);
    let _guards = init_logging(
        "executor",
        std::path::Path::new(&cfg.logging.dir),
        &cfg.logging.level,
        cfg.logging.json,
    );

    let exec_cfg = &cfg.executor;
    let router_endpoint = exec_cfg.router_endpoint.clone();
    let audit_dir = exec_cfg.audit_dir.clone();
    let audit_stream_cap = exec_cfg.audit_stream_cap;
    let metrics_addr_str = exec_cfg.metrics_addr.clone();
    let redis_url = cfg.redis.url.clone();

    info!(
        config = %args.config,
        credentials = %args.credentials,
        router = %router_endpoint,
        metrics = %metrics_addr_str,
        "executor: effective settings"
    );

    if !args.skip_chmod_check {
        if let Err(e) = ensure_owner_only(&args.credentials) {
            anyhow::bail!("credentials: {e}");
        }
    }

    // ── REST clients ─────────────────────────────────────────────────────
    let mut clients: ClientMap = HashMap::new();
    // Accounts the pre-trade module reconciles against. Only Polymarket
    // implements the read side today.
    let mut sources: executor::pretrade::SourceMap = HashMap::new();
    let poly_creds = PolymarketCredentials::load(&args.credentials);
    // Polymarket has one CLOB host. The pre-cutover test host
    // (`clob-v2.polymarket.com`) was retired and no longer resolves, so
    // every environment trades against production with real funds.
    let poly_base = poly_ep::BASE_URL;
    match PolymarketRestClient::new(poly_creds, poly_base).await {
        Ok(c) => {
            let c = Arc::new(c);
            clients.insert(
                ExchangeName::Polymarket,
                c.clone() as Arc<dyn RestOrderClient>,
            );
            sources.insert(ExchangeName::Polymarket, c);
            info!("polymarket: REST client built ({})", poly_base);
        }
        Err(e) => {
            warn!("polymarket: REST client init failed: {e}");
            anyhow::bail!("polymarket REST client could not be initialised");
        }
    }

    // ── Kalshi (optional) ────────────────────────────────────────────────
    // Read from the dedicated `--kalshi-credentials` file (Kalshi creds live
    // separately from polymarket). Built only when that file has a `kalshi`
    // section, so an absent file/section doesn't block startup. Sync
    // constructor (RSA-PSS auth is local). Demo/env selection is future work.
    if !args.skip_chmod_check && std::path::Path::new(&args.kalshi_credentials).exists() {
        if let Err(e) = ensure_owner_only(&args.kalshi_credentials) {
            anyhow::bail!("kalshi credentials: {e}");
        }
    }
    match credentials::kalshi::KalshiCredentials::try_load(&args.kalshi_credentials) {
        Some(kalshi_creds) => {
            match KalshiRestClient::new(
                kalshi_creds,
                endpoints::kalshi::kalshi::EXTERNAL_API_BASE_URL,
            ) {
                Ok(c) => {
                    clients.insert(
                        ExchangeName::Kalshi,
                        Arc::new(c) as Arc<dyn RestOrderClient>,
                    );
                    info!("kalshi: REST client built (external-api)");
                }
                Err(e) => warn!("kalshi: REST client init failed: {e}"),
            }
        }
        None => info!(
            path = %args.kalshi_credentials,
            "kalshi: no credentials file/section — skipping REST client"
        ),
    }

    // ── Redis ────────────────────────────────────────────────────────────
    let redis = match RedisHandle::connect(&redis_url, 10_000).await {
        Ok(h) => Some(h),
        Err(e) => {
            warn!("redis: connect failed ({e}); audit stream + control plane disabled");
            None
        }
    };

    // ── Audit + metrics ──────────────────────────────────────────────────
    let audit_dir_path = PathBuf::from(&audit_dir);
    let audit =
        Arc::new(AuditSink::open(audit_dir_path.clone(), redis.clone(), audit_stream_cap).await?);
    let metrics = Arc::new(Metrics::new());
    let metrics_addr: std::net::SocketAddr = metrics_addr_str.parse()?;
    let metrics_clone = metrics.clone();
    tokio::spawn(async move {
        if let Err(e) = executor::ops::metrics::serve(metrics_clone, metrics_addr).await {
            warn!("metrics: server error: {e}");
        }
    });

    // ── Control + shutdown state ─────────────────────────────────────────
    let control = Arc::new(ControlState::default());
    let shutdown = Arc::new(ShutdownState::default());
    let watcher_shutdown = Arc::new(AtomicBool::new(false));

    // ── Build the Executor orchestrator ──────────────────────────────────
    let executor = Arc::new(Executor::new(ExecutorBuild {
        clients,
        audit: audit.clone(),
        metrics: metrics.clone(),
        control: control.clone(),
        shutdown: shutdown.clone(),
        redis: redis.clone(),
        config_path: PathBuf::from(&args.config),
        sources,
    }));

    // Seed the pre-trade gate from the sibling `pretrade.yaml` (e.g.
    // `configs/<label>/pretrade.yaml`) before serving, so limits are active from the
    // first order. Hot-reload (`executor:reload_config`) re-reads the same file.
    // A pretrade file that exists but does not load stops start-up: running with
    // a limit silently switched off is worse than not running.
    if let Err(e) = executor.load_pretrade_config() {
        anyhow::bail!("pretrade config invalid: {e}");
    }
    info!(pretrade_config = %executor.pretrade_config_path().display(), "executor: pretrade gate seeded");

    // Boot-time registry rehydrate + per-exchange reconcile.
    executor.rehydrate_registry(&audit_dir_path).await;
    for ex in executor.exchanges() {
        if let Some(client) = executor.clients().get(&ex) {
            let (_unknown, _lost) = executor::ops::reconcile::reconcile_one(
                audit.as_ref(),
                ex,
                client.clone(),
                executor.registry(),
            )
            .await;
        }
    }

    // ── Control watcher (only when Redis is up) ──────────────────────────
    if let Some(r) = redis.clone() {
        let exchanges: Vec<_> = executor.exchanges();
        let control_for_watcher = control.clone();
        let watcher_shutdown_clone = watcher_shutdown.clone();
        let callbacks: Arc<dyn executor::control::ControlCallbacks> =
            Arc::new(ExecutorControlCallbacks {
                executor: executor.clone(),
            });
        tokio::spawn(async move {
            run_watcher(
                control_for_watcher,
                r,
                exchanges,
                watcher_shutdown_clone,
                callbacks,
            )
            .await;
        });
    }

    // ── Pre-trade reconcile: keep order / balance / position state in line
    //    with each exchange. Idle while `pretrade.yaml` has it switched off.
    executor.pretrade().sync().spawn(shutdown.clone());
    if let Some(endpoint) = executor
        .pretrade()
        .config()
        .sync
        .user_events_endpoint
        .clone()
    {
        executor
            .pretrade()
            .sync()
            .spawn_user_events(endpoint, shutdown.clone());
    }

    // ── Gateway: ZMQ ROUTER transport ────────────────────────────────────
    let gateway = Gateway::new(
        GatewayConfig {
            bind: router_endpoint.clone(),
        },
        executor.clone(),
    );

    let gateway_handle = tokio::spawn(async move { gateway.run().await });

    tokio::signal::ctrl_c().await?;
    info!("shutdown: SIGINT received");
    watcher_shutdown.store(true, Ordering::Relaxed);
    let unresolved = drain(shutdown, audit, Duration::from_secs(5)).await;
    gateway_handle.abort();

    if unresolved > 0 {
        std::process::exit(1);
    }
    Ok(())
}
