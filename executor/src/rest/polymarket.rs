//! Polymarket CLOB v2 REST order client — backed by the official
//! `polymarket_client_sdk_v2` crate.
//!
//! All wire-level concerns (L2 HMAC auth, EIP-712 v2 order signing, JSON
//! envelope shape, error code mapping) are delegated to the upstream SDK.
//! This module is a thin adapter that:
//!
//!   1. Builds an authenticated SDK `Client<Authenticated<Normal>>` from
//!      `credentials::PolymarketCredentials` (only `eth_priv_key` is
//!      consumed; the SDK derives the L2 trio internally on `authenticate()`).
//!   2. Implements `RestOrderClient` by translating our generic `PlaceOne`
//!      / `OrderAck` types into the SDK's order builder + response types.
//!
//! The hand-rolled HMAC + EIP-712 signing path is gone (was `eip712.rs` +
//! 524-LOC `polymarket.rs`). The SDK owns wire correctness now.

use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use lru::LruCache;
use secrecy::ExposeSecret as _;
use sha2::Sha256;

use async_trait::async_trait;
use chrono::Utc;
use credentials::polymarket::PolymarketCredentials;
use polymarket_client_sdk_v2::auth::state::Authenticated;
use polymarket_client_sdk_v2::auth::{Credentials, LocalSigner, Normal, Signer, Uuid};
use protocol::orders::{
    FillInfo, HeartbeatAck, MarketVersion, OrderAck, OrderError, OrderKind, OrderStatus, PlaceOne,
    Side, Tif,
};
// `LocalSigner` is generic; `from_str` produces this concrete shape (k256
// ECDSA key) — same as `alloy_signer_local::PrivateKeySigner`.
type PrivKeySigner = LocalSigner<k256::ecdsa::SigningKey>;
use polymarket_client_sdk_v2::clob::types::request::{CancelMarketOrderRequest, OrdersRequest};
use polymarket_client_sdk_v2::clob::types::response::PostOrderResponse;
use polymarket_client_sdk_v2::clob::types::SignedOrder;
use polymarket_client_sdk_v2::clob::types::{
    Amount, OrderStatusType, OrderType, Side as SdkSide, SignatureType, TickSize,
};
use polymarket_client_sdk_v2::clob::{Client, Config};
use polymarket_client_sdk_v2::types::{Address, Decimal, U256};
use polymarket_client_sdk_v2::{derive_proxy_wallet, derive_safe_wallet};

use super::{RestOrderClient, TargetPrice};
use crate::error::map_internal;

/// How often `spawn_keep_warm` touches each connection. Short enough to stay
/// inside typical server and load-balancer idle timeouts (60 s and up).
const KEEP_WARM_INTERVAL: std::time::Duration = std::time::Duration::from_secs(20);

/// CLOB order-placement path.
const ORDER_PATH: &str = "/order";

/// Upper bound on cached market versions. Each rolling window mints two new
/// ids, so this covers days of 15-minute markets.
const VERSION_CACHE_CAP: NonZeroUsize = NonZeroUsize::new(4096).unwrap();

/// Polygon mainnet chain id — required by `LocalSigner` for the v2 EIP-712
/// domain.
const POLYGON: u64 = 137;

pub struct PolymarketRestClient {
    /// Authenticated SDK client. `Arc` so per-request futures can hold a
    /// cheap clone (the trait takes `&self`, methods are async).
    client: Arc<Client<Authenticated<Normal>>>,
    /// EOA signer kept on the side because `OrderBuilder::build_sign_and_post`
    /// needs `&S: Signer` per call. The SDK does NOT retain the signer on
    /// `Client` after `authenticate()` — it only keeps the derived L2
    /// `Credentials`. Storing here means signing on the hot path doesn't
    /// re-read the yaml.
    signer: Arc<PrivKeySigner>,
    /// Public Gamma host stays here for `target_price()` — the SDK's
    /// market-discovery surface is shaped differently and `RestOrderClient`
    /// callers rely on this exact accessor.
    http: reqwest::Client,
    /// CLOB host, kept for the unauthenticated order-book lookup in
    /// `market_version()`.
    base_url: String,
    /// Market protocol per asset id. An id never changes protocol, so
    /// entries are never invalidated; the LRU bound only caps memory as
    /// rolling windows mint new ids.
    versions: Mutex<LruCache<String, MarketVersion>>,
}

impl PolymarketRestClient {
    /// Construct an authenticated client. Async because the SDK's
    /// `authenticate()` performs an HTTP round-trip to derive (or fetch) the
    /// L2 api key/secret/passphrase from the EOA signer.
    pub async fn new(
        creds: PolymarketCredentials,
        base_url: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let priv_key = creds
            .eth_priv_key
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("polymarket: eth_priv_key required"))?;
        let signer: PrivKeySigner = LocalSigner::from_str(priv_key)
            .map_err(|e| anyhow::anyhow!("polymarket signer parse: {e}"))?;
        let signer = signer.with_chain_id(Some(POLYGON));

        // Resolve signature flavour. Polymarket retail accounts created via
        // the web UI hold funds in a Gnosis Safe / proxy contract — the EOA
        // can only sign, never be the order `maker`. Submitting a raw-EOA
        // order against such an account 400s with "maker address not allowed,
        // please use the deposit wallet flow". Setting `signature_type` +
        // `funder` on the auth builder switches the SDK into proxy mode.
        let sig_type = parse_signature_type(creds.signature_type.as_deref())?;
        let funder = resolve_funder(&creds, &signer, sig_type)?;

        let base_url: String = base_url.into();

        // Use the API key stored in the credentials file when it is complete.
        // Deriving one sends a signed `POST /auth/api-key`, which can create
        // an extra key on the account, so it happens only when the file holds
        // no key. The SDK does not check stored credentials, so prove them
        // with one authenticated read; a refused key stops start-up rather
        // than silently creating another.
        let client = match stored_api_credentials(&creds) {
            Some(stored) => {
                let c = authenticate(&base_url, &signer, sig_type, funder, Some(stored)).await?;
                c.api_keys().await.map_err(|e| {
                    anyhow::anyhow!(
                        "polymarket: stored API credentials refused ({e}); fix \
                         api_key/secret/passphrase, or remove all three to derive a key"
                    )
                })?;
                tracing::info!("polymarket: using stored API credentials");
                c
            }
            None => authenticate(&base_url, &signer, sig_type, funder, None).await?,
        };
        let client = Arc::new(client);

        // `pool_idle_timeout(None)`: never drop the pooled connection on our
        // side; `spawn_keep_warm` stops the server dropping it on theirs.
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(None)
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .build()?;
        let base_url = base_url.trim_end_matches('/').to_string();

        spawn_keep_warm(http.clone(), base_url.clone(), Arc::downgrade(&client));

        Ok(Self {
            client,
            signer: Arc::new(signer),
            http,
            base_url,
            versions: Mutex::new(LruCache::new(VERSION_CACHE_CAP)),
        })
    }

    /// Resolve which Polymarket protocol `p.symbol` trades on.
    ///
    /// The SDK signs for whichever exchange the builder call selects and
    /// cannot tell the two apart, so a wrong answer here produces an order
    /// the CLOB rejects. Order of preference:
    ///   1. `p.market_version`, set by a caller that read Gamma's `version`.
    ///   2. The per-symbol cache.
    ///   3. The CLOB order book, whose `version` field is `"v2"` on V2
    ///      markets and absent on CTF markets.
    ///
    /// A failed or unrecognised lookup is an error; guessing would sign for
    /// the wrong exchange.
    async fn market_version(&self, p: &PlaceOne) -> Result<MarketVersion, OrderError> {
        if let Some(v) = p.market_version {
            return Ok(v);
        }
        if let Some(v) = self.versions.lock().unwrap().get(&p.symbol).copied() {
            return Ok(v);
        }
        let url = format!("{}/book", self.base_url);
        let resp = self
            .http
            .get(url)
            .query(&[("token_id", p.symbol.as_str())])
            .send()
            .await
            .map_err(|e| OrderError::Network {
                message: format!("polymarket: market version lookup: {e}"),
            })?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| OrderError::Network {
            message: format!("polymarket: market version lookup: {e}"),
        })?;
        if !status.is_success() {
            return Err(OrderError::ExchangeRejected {
                code: Some(status.as_u16().to_string()),
                message: format!(
                    "polymarket: market version lookup for {}: {}",
                    p.symbol,
                    String::from_utf8_lossy(&bytes)
                ),
            });
        }
        let body: serde_json::Value = serde_json::from_slice(&bytes).map_err(map_internal)?;
        let v = version_from_book(&body)?;
        self.versions.lock().unwrap().put(p.symbol.clone(), v);
        Ok(v)
    }

    /// `POST /order` for an SDK-signed order, returning as soon as the CLOB
    /// answers.
    ///
    /// The SDK's own `post_order` (0.7.0+) does not return on a match: when
    /// the response carries trade ids but no settlement hashes it polls
    /// `/trades` every 250 ms for up to 30 s. That would hold the ack of
    /// every filled FAK/FOK past the trading engine's 5 s timeout. The wait
    /// only completes `transaction_hashes`. Status and matched amounts are
    /// always in the immediate response; `transaction_hashes` and
    /// `trade_ids` are best-effort there and either may be empty (a live
    /// fill returned one hash and no trade id). Settlement status arrives
    /// on the user channel.
    ///
    /// Not carried over from the SDK: its retry when the CLOB reports
    /// `order_version_mismatch` during a server version cutover.
    async fn post_signed(&self, signed: &SignedOrder) -> Result<PostOrderResponse, OrderError> {
        let body = serde_json::to_string(signed).map_err(map_internal)?;
        let headers = self.l2_headers("POST", ORDER_PATH, &body)?;
        let resp = self
            .http
            .post(format!("{}{}", self.base_url, ORDER_PATH))
            .headers(headers)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| OrderError::Network {
                message: format!("polymarket: POST {ORDER_PATH}: {e}"),
            })?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| OrderError::Network {
            message: format!("polymarket: POST {ORDER_PATH}: {e}"),
        })?;
        if !status.is_success() {
            return Err(OrderError::ExchangeRejected {
                code: Some(status.as_u16().to_string()),
                message: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        serde_json::from_slice(&bytes).map_err(|e| OrderError::Internal {
            message: format!(
                "polymarket: POST {ORDER_PATH} response: {e}: {}",
                String::from_utf8_lossy(&bytes)
            ),
        })
    }

    /// CLOB L2 auth headers: HMAC-SHA256 over `{timestamp}{method}{path}{body}`
    /// keyed with the url-safe-base64-decoded API secret, the same message
    /// the SDK signs.
    fn l2_headers(
        &self,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<reqwest::header::HeaderMap, OrderError> {
        let creds = self.client.credentials();
        let timestamp = Utc::now().timestamp();
        let signature = l2_signature(
            creds.secret().expose_secret(),
            timestamp,
            method,
            path,
            body,
        )?;
        let mut map = reqwest::header::HeaderMap::new();
        let mut put = |k: &'static str, v: String| -> Result<(), OrderError> {
            map.insert(k, v.parse().map_err(map_internal)?);
            Ok(())
        };
        put("POLY_ADDRESS", self.client.address().to_checksum(None))?;
        put("POLY_API_KEY", creds.key().to_string())?;
        put(
            "POLY_PASSPHRASE",
            creds.passphrase().expose_secret().to_string(),
        )?;
        put("POLY_SIGNATURE", signature)?;
        put("POLY_TIMESTAMP", timestamp.to_string())?;
        Ok(map)
    }

    /// Fetch the strike `line` (and optional bounds) for a market by slug
    /// from Polymarket's public Gamma API. Unauthenticated. Kept here
    /// because the SDK's market-discovery surface is shaped differently and
    /// `RestOrderClient` callers rely on this exact accessor.
    pub async fn target_price(&self, slug: &str) -> Result<TargetPrice, OrderError> {
        use endpoints::polymarket::polymarket::gamma;
        let url = format!("{}{}{}", gamma::BASE_URL, gamma::MARKET_BY_SLUG, slug);
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| OrderError::Network {
                message: e.to_string(),
            })?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| OrderError::Network {
            message: e.to_string(),
        })?;
        if !status.is_success() {
            return Err(OrderError::ExchangeRejected {
                code: Some(status.as_u16().to_string()),
                message: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let body: serde_json::Value = serde_json::from_slice(&bytes).map_err(map_internal)?;
        let f = |k: &str| {
            body.get(k).and_then(|v| match v {
                serde_json::Value::Number(n) => n.as_f64(),
                serde_json::Value::String(s) => s.parse::<f64>().ok(),
                _ => None,
            })
        };
        Ok(TargetPrice {
            line: f("line"),
            lower: f("lowerBound"),
            upper: f("upperBound"),
        })
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Parse `signature_type` from credentials. Accepts `eoa`, `proxy`,
/// `gnosis_safe`, `deposit_wallet` (case-insensitive). Returns `Ok(None)`
/// when unset to mean "let the SDK pick its default (Eoa)".
///
/// `deposit_wallet` is Polymarket's default smart wallet for accounts
/// created since 2026-05-04; its orders carry an EIP-1271 signature
/// (`SignatureType::Poly1271`, wire value 3).
fn parse_signature_type(s: Option<&str>) -> anyhow::Result<Option<SignatureType>> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "eoa" => Ok(Some(SignatureType::Eoa)),
            "proxy" | "poly_proxy" | "polyproxy" => Ok(Some(SignatureType::Proxy)),
            "gnosis_safe" | "gnosissafe" | "safe" => Ok(Some(SignatureType::GnosisSafe)),
            "deposit_wallet" | "depositwallet" | "poly1271" | "poly_1271" => {
                Ok(Some(SignatureType::Poly1271))
            }
            other => Err(anyhow::anyhow!(
                "polymarket: unknown signature_type {other:?} \
                 (expected eoa|proxy|gnosis_safe|deposit_wallet)"
            )),
        },
    }
}

/// Pick the funder address. Priority:
///   1. `creds.funder` if set (parsed as 0x-hex).
///   2. For Proxy/GnosisSafe sig types, derive deterministically from the
///      signer's EOA via the SDK helpers.
///   3. Otherwise `None` (raw EOA flow — SDK uses signer.address() as maker).
///
/// A Deposit Wallet address cannot be derived here (it depends on the
/// factory and beacon in use when the wallet was deployed), so `funder` is
/// mandatory for `deposit_wallet`.
fn resolve_funder(
    creds: &PolymarketCredentials,
    signer: &PrivKeySigner,
    sig_type: Option<SignatureType>,
) -> anyhow::Result<Option<Address>> {
    if let Some(f) = creds.funder.as_deref().filter(|s| !s.is_empty()) {
        let addr = Address::from_str(f)
            .map_err(|e| anyhow::anyhow!("polymarket: funder parse {f:?}: {e}"))?;
        return Ok(Some(addr));
    }
    let eoa = signer.address();
    match sig_type {
        Some(SignatureType::Proxy) => Ok(derive_proxy_wallet(eoa, POLYGON)),
        Some(SignatureType::GnosisSafe) => Ok(derive_safe_wallet(eoa, POLYGON)),
        Some(SignatureType::Poly1271) => Err(anyhow::anyhow!(
            "polymarket: signature_type deposit_wallet requires `funder` \
             (the deposit wallet address) in the credentials file"
        )),
        _ => Ok(None),
    }
}

/// The API key trio from the credentials file, when all three parts are
/// present and the key is a UUID. Anything less means "derive one".
fn stored_api_credentials(creds: &PolymarketCredentials) -> Option<Credentials> {
    let key = Uuid::parse_str(creds.api_key.trim()).ok()?;
    let secret = creds.secret.trim();
    let passphrase = creds.passphrase.as_deref().map(str::trim).unwrap_or("");
    if secret.is_empty() || passphrase.is_empty() {
        return None;
    }
    Some(Credentials::new(
        key,
        secret.to_string(),
        passphrase.to_string(),
    ))
}

/// Build an authenticated SDK client. With `stored` the SDK uses that API
/// key as-is; without it the SDK creates or derives one from the signer.
async fn authenticate(
    base_url: &str,
    signer: &PrivKeySigner,
    sig_type: Option<SignatureType>,
    funder: Option<Address>,
    stored: Option<Credentials>,
) -> anyhow::Result<Client<Authenticated<Normal>>> {
    let unauth = Client::new(base_url, Config::default())
        .map_err(|e| anyhow::anyhow!("polymarket sdk Client::new: {e}"))?;
    let mut auth = unauth.authentication_builder(signer);
    if let Some(t) = sig_type {
        auth = auth.signature_type(t);
    }
    if let Some(f) = funder {
        auth = auth.funder(f);
    }
    if let Some(c) = stored {
        auth = auth.credentials(c);
    }
    auth.authenticate()
        .await
        .map_err(|e| anyhow::anyhow!("polymarket sdk authenticate: {e}"))
}

/// Keep both HTTP connection pools to the CLOB open.
///
/// Orders are posted on `http` and everything else (cancels, lookups) goes
/// through the SDK's own client. Either connection is closed by the server
/// after an idle spell, and the next request then pays a TCP + TLS
/// handshake. A cheap unauthenticated GET on each, well inside the idle
/// window, keeps them established.
///
/// The task ends when the SDK client is dropped.
fn spawn_keep_warm(
    http: reqwest::Client,
    base_url: String,
    client: std::sync::Weak<Client<Authenticated<Normal>>>,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(KEEP_WARM_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(client) = client.upgrade() else {
                return;
            };
            // Failures are expected now and then (network blips) and only
            // cost a handshake on the next order, so they are not logged
            // above debug.
            if let Err(e) = http.get(format!("{base_url}/time")).send().await {
                tracing::debug!("polymarket keep-warm (order pool): {e}");
            }
            if let Err(e) = client.server_time().await {
                tracing::debug!("polymarket keep-warm (sdk pool): {e}");
            }
        }
    });
}

/// Seed the SDK's tick-size cache from a caller-supplied value, so the order
/// build does not fetch `/tick-size`. An unrecognised value is ignored and
/// the SDK falls back to fetching.
fn seed_tick_size(client: &Client<Authenticated<Normal>>, id: U256, tick_size: Option<f64>) {
    if let Some(ts) = tick_size.and_then(parse_tick_size) {
        client.set_tick_size(id, ts);
    }
}

/// Map a tick size as sent on the wire (`0.01`) to the SDK's enum. `None`
/// for anything that is not one of Polymarket's tick sizes.
fn parse_tick_size(tick_size: f64) -> Option<TickSize> {
    let d = Decimal::from_str(&tick_size.to_string()).ok()?;
    TickSize::try_from(d.normalize()).ok()
}

fn map_sdk_err(e: impl std::fmt::Display) -> OrderError {
    // The SDK's error type is opaque enough that "ExchangeRejected" is the
    // most truthful default. If we need finer granularity later we can match
    // on `polymarket_client_sdk_v2::error::Error` variants explicitly.
    OrderError::ExchangeRejected {
        code: None,
        message: e.to_string(),
    }
}

fn dec(v: f64) -> Result<Decimal, OrderError> {
    Decimal::try_from(v).map_err(|e| OrderError::Internal {
        message: format!("polymarket: bad decimal {v}: {e}"),
    })
}

/// Signature for the `POLY_SIGNATURE` header. Mirrors the SDK's `auth::hmac`
/// and `to_message`, including its single-to-double quote replacement in the
/// body.
fn l2_signature(
    secret: &str,
    timestamp: i64,
    method: &str,
    path: &str,
    body: &str,
) -> Result<String, OrderError> {
    let key = URL_SAFE.decode(secret).map_err(map_internal)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).map_err(map_internal)?;
    let body = body.replace('\'', "\"");
    mac.update(format!("{timestamp}{method}{path}{body}").as_bytes());
    Ok(URL_SAFE.encode(mac.finalize().into_bytes()))
}

/// Read the market protocol from a CLOB `/book` response.
fn version_from_book(body: &serde_json::Value) -> Result<MarketVersion, OrderError> {
    match body.get("version") {
        None | Some(serde_json::Value::Null) => Ok(MarketVersion::V1),
        Some(serde_json::Value::String(s)) if s == "v1" => Ok(MarketVersion::V1),
        Some(serde_json::Value::String(s)) if s == "v2" => Ok(MarketVersion::V2),
        Some(other) => Err(OrderError::Internal {
            message: format!("polymarket: unsupported market version {other}"),
        }),
    }
}

fn parse_token_id(s: &str) -> Result<U256, OrderError> {
    U256::from_str(s).map_err(|e| OrderError::Internal {
        message: format!("polymarket: token_id parse failed: {e}"),
    })
}

fn to_sdk_side(s: Side) -> SdkSide {
    match s {
        Side::Buy => SdkSide::Buy,
        Side::Sell => SdkSide::Sell,
    }
}

fn to_sdk_order_type(t: Tif) -> OrderType {
    match t {
        Tif::Gtc => OrderType::GTC,
        Tif::Gtd => OrderType::GTD,
        // FAK (Fill-And-Kill) is CLOB v2's IOC: fill what crosses now at
        // `px` or better, cancel the remainder. FOK would be all-or-nothing.
        Tif::Ioc => OrderType::FAK,
        Tif::Fok => OrderType::FOK,
    }
}

// Market orders on Polymarket CLOB v2 only accept FAK or FOK.
fn to_sdk_market_order_type(t: Tif) -> Result<OrderType, OrderError> {
    match t {
        Tif::Fok => Ok(OrderType::FOK),
        Tif::Ioc => Ok(OrderType::FAK),
        Tif::Gtc | Tif::Gtd => Err(OrderError::Internal {
            message: format!("polymarket market order: unsupported tif {t:?} (use IOC/FOK)"),
        }),
    }
}

// Side-specific market-order amount semantics on Polymarket:
//
//   Buy  → `qty` is USDC NOTIONAL. The SDK back-computes share count by
//          walking the ask book; `maker = qty`, `taker = qty / cutoff_price`.
//          We must use `Amount::usdc` because the venue requires the maker
//          amount to have ≤ 2 USDC decimals — using `Amount::shares` on a
//          buy yields a fractional USDC notional that fails the precision
//          check (`maker buy orders ... max accuracy of 2 decimals`).
//
//   Sell → `qty` is SHARE COUNT. The SDK back-computes USDC by walking
//          the bid book; `maker = qty` shares, `taker = qty * cutoff_price`
//          USDC. The SDK explicitly rejects `Amount::usdc` for sells
//          (`Sell Orders must specify their amounts in shares`), so this
//          path is non-negotiable.
//
// Net effect on the trading-engine API:
//   `place_market(side="buy",  qty=N)` → spend N USDC
//   `place_market(side="sell", qty=N)` → sell N shares
fn to_market_amount(qty: f64, side: Side) -> Result<Amount, OrderError> {
    let d = dec(qty)?;
    let res = match side {
        Side::Buy => Amount::usdc(d),
        Side::Sell => Amount::shares(d),
    };
    res.map_err(|e| OrderError::Internal {
        message: format!("polymarket market order: amount build failed: {e}"),
    })
}

fn map_status(s: &OrderStatusType) -> OrderStatus {
    match s {
        OrderStatusType::Live => OrderStatus::New,
        OrderStatusType::Matched => OrderStatus::PartiallyFilled,
        OrderStatusType::Canceled => OrderStatus::Canceled,
        OrderStatusType::Delayed => OrderStatus::New,
        OrderStatusType::Unmatched => OrderStatus::New,
        OrderStatusType::Unknown(s) => match s.to_uppercase().as_str() {
            "FILLED" | "EXECUTED" => OrderStatus::Filled,
            "REJECTED" => OrderStatus::Rejected,
            "EXPIRED" => OrderStatus::Expired,
            _ => OrderStatus::New,
        },
        // `OrderStatusType` is `#[non_exhaustive]` — future SDK variants land
        // here. Default to `New` rather than panicking; the gateway logs it.
        _ => OrderStatus::New,
    }
}

/// Status of an order just posted.
///
/// The CLOB answers `matched` for any synchronous match, whether or not the
/// order was consumed, so the matched amounts decide between `Filled` and
/// `PartiallyFilled`. `making` is what the order gave and `taking` what it
/// received: collateral and shares for a BUY, shares and collateral for a
/// SELL.
///
/// What counts as complete follows the CLOB's own target: shares for a SELL
/// and for a resting BUY, collateral for an immediate (FAK/FOK or market)
/// BUY. An immediate limit BUY is a budget of `px * qty`; when it matches
/// below `px` it buys more than `qty` shares, which is also complete.
///
/// `PartiallyFilled` on an IOC order means the remainder was cancelled, not
/// that it rests.
fn ack_status(p: &PlaceOne, status: &OrderStatusType, making: f64, taking: f64) -> OrderStatus {
    if !matches!(status, OrderStatusType::Matched) {
        return map_status(status);
    }
    // Amounts are 6-decimal fixed point on the wire.
    let reached = |got: f64, target: f64| got + 1e-6 >= target;
    let complete = match (p.side, p.kind) {
        (Side::Sell, _) => reached(making, p.qty),
        (Side::Buy, OrderKind::Market) => reached(making, p.qty),
        (Side::Buy, OrderKind::Limit) => {
            reached(taking, p.qty)
                || (matches!(p.tif, Tif::Ioc | Tif::Fok) && reached(making, p.px * p.qty))
        }
    };
    if complete {
        OrderStatus::Filled
    } else {
        OrderStatus::PartiallyFilled
    }
}

fn now_ns() -> i64 {
    Utc::now().timestamp_nanos_opt().unwrap_or(0)
}

/// Project the SDK's `PostOrderResponse` (returned by `build_sign_and_post`)
/// onto our protocol-level [`FillInfo`]. Decimals lower to `f64` (lossless at
/// CLOB tick/size granularity); `B256` hashes render as `0x`-prefixed hex.
/// An empty `error_msg` is normalized to `None`.
fn fill_info(resp: &PostOrderResponse) -> FillInfo {
    FillInfo {
        making_amount: dec_to_f64(resp.making_amount),
        taking_amount: dec_to_f64(resp.taking_amount),
        success: resp.success,
        error_msg: resp.error_msg.as_ref().filter(|s| !s.is_empty()).cloned(),
        transaction_hashes: resp
            .transaction_hashes
            .iter()
            .map(|h| format!("{h:#x}"))
            .collect(),
        trade_ids: resp.trade_ids.clone(),
    }
}

fn dec_to_f64(d: Decimal) -> f64 {
    d.to_string().parse().unwrap_or(0.0)
}

// ── Trait impl ──────────────────────────────────────────────────────────────

#[async_trait]
impl RestOrderClient for PolymarketRestClient {
    async fn place(&self, p: &PlaceOne) -> Result<OrderAck, OrderError> {
        // The SDK builds and signs: `limit_order()` / `market_order()` ->
        // typestate builder -> `build()` -> `sign()`. It handles the EIP-712
        // domain, struct hash, secp256k1 signing, and JSON envelope. The
        // HTTP post is ours (`post_signed`), not `build_sign_and_post`.
        //
        // V2 markets must go through `position_id()`, which selects
        // ExchangeV3 (domain version "3"); `token_id()` keeps the CTF
        // exchange (domain version "2"). Both carry the same decimal id.
        let id = parse_token_id(&p.symbol)?;
        let v2 = self.market_version(p).await? == MarketVersion::V2;
        seed_tick_size(&self.client, id, p.tick_size);
        let order = match p.kind {
            OrderKind::Limit => {
                let b = self.client.limit_order();
                let b = if v2 {
                    b.position_id(id)
                } else {
                    b.token_id(id)
                };
                b.side(to_sdk_side(p.side))
                    .price(dec(p.px)?)
                    .size(dec(p.qty)?)
                    .order_type(to_sdk_order_type(p.tif))
                    .build()
                    .await
                    .map_err(map_sdk_err)?
            }
            OrderKind::Market => {
                let b = self.client.market_order();
                let b = if v2 {
                    b.position_id(id)
                } else {
                    b.token_id(id)
                };
                b.side(to_sdk_side(p.side))
                    .amount(to_market_amount(p.qty, p.side)?)
                    .order_type(to_sdk_market_order_type(p.tif)?)
                    .build()
                    .await
                    .map_err(map_sdk_err)?
            }
        };
        let signed = self
            .client
            .sign(self.signer.as_ref(), order)
            .await
            .map_err(map_sdk_err)?;
        let resp = self.post_signed(&signed).await?;

        Ok(OrderAck {
            client_oid: p.client_oid.clone(),
            exchange_oid: resp.order_id.clone(),
            status: ack_status(
                p,
                &resp.status,
                dec_to_f64(resp.making_amount),
                dec_to_f64(resp.taking_amount),
            ),
            ex_timestamp: 0,
            recv_timestamp: now_ns(),
            fill: Some(fill_info(&resp)),
        })
    }

    async fn place_batch(
        &self,
        os: &[PlaceOne],
    ) -> Result<Vec<Result<OrderAck, OrderError>>, OrderError> {
        // The SDK's `post_orders(Vec<SignedOrder>)` requires us to construct
        // each `SignedOrder` ourselves first; per-leg failure isolation is
        // simpler if we just iterate `place()`. Network cost is the same
        // (one HTTP per order under either path).
        let mut out = Vec::with_capacity(os.len());
        for p in os {
            out.push(self.place(p).await);
        }
        Ok(out)
    }

    async fn update(
        &self,
        _client_oid: &str,
        _exchange_oid: &str,
        _new_px: Option<f64>,
        _new_qty: Option<f64>,
    ) -> Result<OrderAck, OrderError> {
        Err(OrderError::Internal {
            message: "polymarket.update: no native amend on CLOB v2; emulate via cancel+place"
                .into(),
        })
    }

    async fn cancel(&self, exchange_oid: &str) -> Result<OrderAck, OrderError> {
        let _ = self
            .client
            .cancel_order(exchange_oid)
            .await
            .map_err(map_sdk_err)?;
        Ok(OrderAck {
            client_oid: String::new(),
            exchange_oid: exchange_oid.to_string(),
            status: OrderStatus::Canceled,
            ex_timestamp: 0,
            recv_timestamp: now_ns(),
            fill: None,
        })
    }

    async fn cancel_all(&self) -> Result<u32, OrderError> {
        let resp = self.client.cancel_all_orders().await.map_err(map_sdk_err)?;
        Ok(resp.canceled.len() as u32)
    }

    async fn cancel_market(&self, symbol: &str) -> Result<u32, OrderError> {
        // CLOB v2's `/cancel-market-orders` accepts either a market condition
        // id (B256) OR an asset_id (U256). `RestOrderClient::cancel_market`
        // takes a generic `symbol` string — try as token id (decimal U256)
        // since that's what `PlaceOne.symbol` carries.
        let asset_id = parse_token_id(symbol)?;
        // `CancelMarketOrderRequest` is `#[non_exhaustive]`; use its derived
        // builder instead of struct-literal syntax.
        let req = CancelMarketOrderRequest::builder()
            .asset_id(asset_id)
            .build();
        let resp = self
            .client
            .cancel_market_orders(&req)
            .await
            .map_err(map_sdk_err)?;
        Ok(resp.canceled.len() as u32)
    }

    async fn get_order(&self, exchange_oid: &str) -> Result<OrderStatus, OrderError> {
        self.order_status(exchange_oid).await
    }

    async fn get_orders(&self) -> Result<Vec<OrderAck>, OrderError> {
        let req = OrdersRequest::default();
        let page = self.client.orders(&req, None).await.map_err(map_sdk_err)?;
        Ok(page
            .data
            .into_iter()
            .map(|o| OrderAck {
                client_oid: String::new(),
                exchange_oid: o.id,
                status: map_status(&o.status),
                ex_timestamp: 0,
                recv_timestamp: now_ns(),
                fill: None,
            })
            .collect())
    }

    async fn order_status(&self, exchange_oid: &str) -> Result<OrderStatus, OrderError> {
        let o = self.client.order(exchange_oid).await.map_err(map_sdk_err)?;
        Ok(map_status(&o.status))
    }

    async fn heartbeat(&self) -> Result<HeartbeatAck, OrderError> {
        // CLOB v2's `/v1/heartbeats` has no next-due semantics. The SDK
        // gates heartbeat support behind a feature we don't enable, so
        // return a no-op ack that the gateway treats as "always alive."
        Ok(HeartbeatAck {
            next_due_ms: u64::MAX,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(yaml: &str) -> PolymarketCredentials {
        serde_json::from_str(yaml).unwrap()
    }

    fn test_signer() -> PrivKeySigner {
        LocalSigner::from_str("0x0000000000000000000000000000000000000000000000000000000000000001")
            .unwrap()
    }

    fn order(side: Side, kind: OrderKind, px: f64, qty: f64, tif: Tif) -> PlaceOne {
        PlaceOne {
            client_oid: "t".into(),
            symbol: "1".into(),
            side,
            kind,
            px,
            qty,
            tif,
            market_version: None,
            tick_size: None,
        }
    }

    #[test]
    fn matched_ack_is_filled_only_when_the_target_is_reached() {
        use OrderStatus::{Filled, New, PartiallyFilled};
        let m = OrderStatusType::Matched;

        // The live case: FAK BUY 5 @ 0.35 matched at 0.25 spends the whole
        // 1.75 budget and receives 7 shares.
        let fak = order(Side::Buy, OrderKind::Limit, 0.35, 5.0, Tif::Ioc);
        assert_eq!(ack_status(&fak, &m, 1.75, 7.0), Filled);
        // Only 2 shares were on offer inside the limit.
        assert_eq!(ack_status(&fak, &m, 0.5, 2.0), PartiallyFilled);
        // Share target reached without spending the whole budget.
        assert_eq!(ack_status(&fak, &m, 1.5, 5.0), Filled);

        // A resting BUY targets shares, so spending px * qty is not the test.
        let gtc = order(Side::Buy, OrderKind::Limit, 0.35, 5.0, Tif::Gtc);
        assert_eq!(ack_status(&gtc, &m, 0.75, 3.0), PartiallyFilled);
        assert_eq!(ack_status(&gtc, &m, 1.25, 5.0), Filled);

        // SELL gives shares; market BUY gives collateral (`qty` is USDC).
        let sell = order(Side::Sell, OrderKind::Limit, 0.30, 5.0, Tif::Ioc);
        assert_eq!(ack_status(&sell, &m, 5.0, 1.6), Filled);
        assert_eq!(ack_status(&sell, &m, 3.0, 0.96), PartiallyFilled);
        let mkt = order(Side::Buy, OrderKind::Market, 0.0, 2.0, Tif::Ioc);
        assert_eq!(ack_status(&mkt, &m, 2.0, 7.4), Filled);
        assert_eq!(ack_status(&mkt, &m, 1.2, 4.0), PartiallyFilled);

        // Anything other than `matched` keeps the plain mapping.
        assert_eq!(ack_status(&gtc, &OrderStatusType::Live, 0.0, 0.0), New);
    }

    #[test]
    fn deposit_wallet_is_a_known_signature_type() {
        for name in ["deposit_wallet", "Deposit_Wallet", "poly1271", "POLY_1271"] {
            assert!(matches!(
                parse_signature_type(Some(name)).unwrap(),
                Some(SignatureType::Poly1271)
            ));
        }
        assert!(matches!(
            parse_signature_type(Some("gnosis_safe")).unwrap(),
            Some(SignatureType::GnosisSafe)
        ));
        assert!(parse_signature_type(None).unwrap().is_none());
        assert!(parse_signature_type(Some("nope")).is_err());
    }

    #[test]
    fn deposit_wallet_requires_an_explicit_funder() {
        let signer = test_signer();
        let none = creds(r#"{}"#);
        let err = resolve_funder(&none, &signer, Some(SignatureType::Poly1271)).unwrap_err();
        assert!(err.to_string().contains("requires `funder`"), "{err}");

        let with = creds(r#"{"funder":"0x9cF7A224d510680a92a192E927Af850e0d43EBD8"}"#);
        let f = resolve_funder(&with, &signer, Some(SignatureType::Poly1271)).unwrap();
        assert_eq!(
            f,
            Some(Address::from_str("0x9cF7A224d510680a92a192E927Af850e0d43EBD8").unwrap())
        );
        // Safe and proxy addresses are still derived when `funder` is absent.
        assert!(
            resolve_funder(&none, &signer, Some(SignatureType::GnosisSafe))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn stored_api_credentials_need_all_three_parts() {
        let key = "f467bf49-b1b2-6a4a-11da-7a8b0d573dc3";
        let full = creds(&format!(
            r#"{{"api_key":"{key}","secret":"c2VjcmV0","passphrase":"pass"}}"#
        ));
        let c = stored_api_credentials(&full).expect("complete trio");
        assert_eq!(c.key().to_string(), key);

        for partial in [
            r#"{"api_key":"","secret":"c2VjcmV0","passphrase":"pass"}"#.to_string(),
            r#"{"api_key":"<your-api-key>","secret":"c2VjcmV0","passphrase":"pass"}"#.to_string(),
            format!(r#"{{"api_key":"{key}","secret":"","passphrase":"pass"}}"#),
            format!(r#"{{"api_key":"{key}","secret":"c2VjcmV0"}}"#),
        ] {
            assert!(
                stored_api_credentials(&creds(&partial)).is_none(),
                "{partial} must fall back to deriving"
            );
        }
    }

    #[test]
    fn tick_size_maps_wire_values_to_the_sdk_enum() {
        assert_eq!(parse_tick_size(0.01), Some(TickSize::Hundredth));
        assert_eq!(parse_tick_size(0.1), Some(TickSize::Tenth));
        assert_eq!(parse_tick_size(0.001), Some(TickSize::Thousandth));
        assert_eq!(parse_tick_size(0.0001), Some(TickSize::TenThousandth));
        // Not a Polymarket tick size: ignored, the SDK fetches it instead.
        assert_eq!(parse_tick_size(0.02), None);
        assert_eq!(parse_tick_size(0.0), None);
        assert_eq!(parse_tick_size(f64::NAN), None);
    }

    #[test]
    fn l2_signature_matches_the_sdk_vector() {
        // Vector from the SDK's own `auth` tests (`hmac_succeeds`).
        let sig = l2_signature(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            1_000_000,
            "test-sign",
            "/orders",
            r#"{"hash":"0x123"}"#,
        )
        .unwrap();
        assert_eq!(sig, "4gJVbox-R6XlDK4nlaicig0_ANVL1qdcahiL8CXfXLM=");
        // Single quotes in a body are signed as double quotes, as the SDK does.
        assert_eq!(
            l2_signature("AAAA", 5, "POST", "/order", "{'a':1}").unwrap(),
            l2_signature("AAAA", 5, "POST", "/order", "{\"a\":1}").unwrap()
        );
    }

    #[test]
    fn book_version_selects_the_protocol() {
        use serde_json::json;
        let v = |b| version_from_book(&b);
        assert_eq!(v(json!({"version": "v2"})).unwrap(), MarketVersion::V2);
        assert_eq!(v(json!({"version": "v1"})).unwrap(), MarketVersion::V1);
        // CTF books carry no `version` key.
        assert_eq!(v(json!({"bids": []})).unwrap(), MarketVersion::V1);
        // An unknown protocol must not be signed as either.
        assert!(v(json!({"version": "v3"})).is_err());
        assert!(v(json!({"version": 2})).is_err());
    }

    #[test]
    fn limit_tif_mapping() {
        assert_eq!(to_sdk_order_type(Tif::Gtc), OrderType::GTC);
        assert_eq!(to_sdk_order_type(Tif::Gtd), OrderType::GTD);
        assert_eq!(to_sdk_order_type(Tif::Ioc), OrderType::FAK);
        assert_eq!(to_sdk_order_type(Tif::Fok), OrderType::FOK);
    }

    #[test]
    fn market_tif_mapping() {
        assert_eq!(to_sdk_market_order_type(Tif::Ioc).unwrap(), OrderType::FAK);
        assert_eq!(to_sdk_market_order_type(Tif::Fok).unwrap(), OrderType::FOK);
        assert!(to_sdk_market_order_type(Tif::Gtc).is_err());
    }
}
