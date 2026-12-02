//! Polymarket Explorer — public per-user + market data proxy.
//!
//! Powers the frontend `/pm-explorer` page, which lets you inspect ANY
//! Polymarket account by wallet address (the same data the public
//! polymarket.com profile renders). All upstream surfaces here are public /
//! unauthenticated and keyed by the user's **proxy wallet address**. We proxy
//! them server-side so the browser keeps talking only to `/api` (no CORS) and
//! so we can cache the heavier, slow-changing responses in Redis.
//!
//! Upstream is Polymarket's Data API v2 (verified live 2026-12-03). Data API
//! v1 and the separate `lb-api` / `user-pnl-api` hosts were retired on
//! 2026-11-02 and answer `410 Gone`.
//!   - `/v2/positions?user=<wallet>[&status=CLOSED]`
//!   - `/v2/trades?user=<wallet>`, `/v2/activity?user=<wallet>[&type=TRADE]`
//!   - `/v2/value?user=<wallet>`, `/v2/user-pnl?user=<wallet>`
//!   - `/v2/holders?condition=<conditionId>`
//!   - `/v2/leaderboard?sort_by=VOLUME|PNL&time_period=<p>`
//!   - `https://gamma-api.polymarket.com/markets/slug/<slug>`  (liquidity/volume)
//!
//! v2 wraps every payload in `data` and uses snake_case. The handlers
//! translate back to the v1 shapes (bare arrays, camelCase, v1 field names)
//! that the frontend types in `frontend/src/lib/api.ts` describe, so this
//! module is the only place that knows about the upstream change.
//!
//! Routes:
//!   - `/api/pm/positions/:wallet`
//!   - `/api/pm/activity/:wallet`        (`?type=`, `?limit=`)
//!   - `/api/pm/value/:wallet`
//!   - `/api/pm/holders/:condition_id`
//!   - `/api/pm/leaderboard`             (`?metric=volume|profit&window=&limit=`)
//!   - `/api/pm/market/:slug`
//!   - `/api/pm/resolve/:id`             (address → echo; username → best-effort)

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    response::Json,
};
use serde::Deserialize;

use crate::error::ApiError;
use crate::state::AppState;

pub(crate) const DATA_API: &str = "https://data-api.polymarket.com";
const GAMMA_API: &str = "https://gamma-api.polymarket.com";
const SITE_API: &str = "https://polymarket.com/api";

// ── helpers ──────────────────────────────────────────────────────────────────

/// True for a `0x`-prefixed 40-hex-char EVM address.
fn is_address(s: &str) -> bool {
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"));
    matches!(hex, Some(h) if h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Validate + normalise a wallet path param, or 400.
fn require_address(raw: &str) -> Result<String, ApiError> {
    let w = raw.trim();
    if is_address(w) {
        Ok(w.to_lowercase())
    } else {
        Err(ApiError::BadRequest(format!(
            "'{raw}' is not a 0x wallet address"
        )))
    }
}

/// Minimal percent-encoder for a single query value (the workspace has no
/// `urlencoding` dep). Encodes everything outside the RFC3986 unreserved set.
fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn fetch_json(
    http: &reqwest::Client,
    url: &str,
    what: &str,
) -> Result<serde_json::Value, ApiError> {
    let resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| ApiError::Network(format!("{what}: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::Network(format!("{what}: HTTP {}", resp.status())));
    }
    resp.json()
        .await
        .map_err(|e| ApiError::Decode(format!("{what} json: {e}")))
}

/// GET a Data API v2 route and return its `data` payload with every object
/// key converted to camelCase. `path_and_query` starts after `/v2/`.
///
/// Only the first page is read: every caller asks for a bounded, newest-first
/// or best-first view, not a complete listing.
async fn fetch_v2(
    http: &reqwest::Client,
    path_and_query: &str,
    what: &str,
) -> Result<serde_json::Value, ApiError> {
    let url = format!("{DATA_API}/v2/{path_and_query}");
    let mut body = fetch_json(http, &url, what).await?;
    Ok(camelize(
        body.get_mut("data")
            .map(serde_json::Value::take)
            .unwrap_or_default(),
    ))
}

/// `snake_case` → `camelCase` for one key.
fn camel_key(k: &str) -> String {
    let mut out = String::with_capacity(k.len());
    let mut upper = false;
    for c in k.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Recursively camelCase every object key.
fn camelize(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .map(|(k, v)| (camel_key(&k), camelize(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(camelize).collect()),
        other => other,
    }
}

/// Copy `from` to `to` on every row of an array payload, for fields v2
/// renamed (not just re-cased). Rows that already have `to` are left alone.
fn alias_rows(v: &mut serde_json::Value, aliases: &[(&str, &str)]) {
    let Some(rows) = v.as_array_mut() else { return };
    for row in rows {
        let Some(obj) = row.as_object_mut() else {
            continue;
        };
        for (from, to) in aliases {
            if !obj.contains_key(*to) {
                if let Some(val) = obj.get(*from).cloned() {
                    obj.insert((*to).to_string(), val);
                }
            }
        }
    }
}

/// An empty v2 listing is `data: null` or `[]`; the frontend expects `[]`.
fn rows_or_empty(v: serde_json::Value) -> serde_json::Value {
    if v.is_array() {
        v
    } else {
        serde_json::json!([])
    }
}

/// Cache-first fetch: return the cached JSON if present, else fetch via
/// `build` and store it with `ttl` seconds (SET EX, no NX needed — last writer
/// wins is fine for read-only snapshots). Mirrors the pattern in `spot.rs`.
async fn cached<F>(
    s: &AppState,
    key: &str,
    ttl: u64,
    build: F,
) -> Result<serde_json::Value, ApiError>
where
    F: std::future::Future<Output = Result<serde_json::Value, ApiError>>,
{
    if let Some(bytes) = s.redis.get_raw(key).await {
        if let Ok(text) = std::str::from_utf8(&bytes) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
                return Ok(v);
            }
        }
    }
    let v = build.await?;
    let _: Result<(), redis::RedisError> = redis::cmd("SET")
        .arg(key)
        .arg(v.to_string())
        .arg("EX")
        .arg(ttl)
        .query_async(&mut s.redis.raw())
        .await;
    Ok(v)
}

// ── query params ─────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub(crate) struct ActivityQuery {
    /// Optional event-type filter (e.g. `TRADE`). Forwarded as `type=`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub limit: Option<u32>,
}

/// Shared list knobs for `/closed-positions` and `/trades`.
#[derive(Deserialize)]
pub(crate) struct ListQuery {
    pub limit: Option<u32>,
    #[serde(rename = "sortBy")]
    pub sort_by: Option<String>,
    #[serde(rename = "sortDirection")]
    pub sort_direction: Option<String>,
    /// `/trades` only: restrict to taker-side fills (default true).
    #[serde(rename = "takerOnly")]
    pub taker_only: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct PnlQuery {
    /// `1d`, `1w`, `1m`, or `all` (default).
    pub interval: Option<String>,
    /// Point granularity: `1h` or `1d` (default).
    pub fidelity: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct LeaderboardQuery {
    /// `volume` (default) or `profit`.
    pub metric: Option<String>,
    /// `all` (default), `7d`, `30d`.
    pub window: Option<String>,
    pub limit: Option<u32>,
}

// ── handlers ─────────────────────────────────────────────────────────────────

pub(crate) async fn get_positions(
    State(s): State<Arc<AppState>>,
    Path(wallet): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let w = require_address(&wallet)?;
    // Default status is OPEN, which still lists held positions that have
    // become redeemable (each row carries the `redeemable` flag).
    let mut v = rows_or_empty(
        fetch_v2(
            &s.gamma,
            &format!("positions?user={w}&limit=500"),
            "positions",
        )
        .await?,
    );
    alias_rows(
        &mut v,
        &[
            ("tokenId", "asset"),
            ("currentSize", "size"),
            ("currentPrice", "curPrice"),
            ("unrealizedPnl", "cashPnl"),
        ],
    );
    // v1 `initialValue` was the entry cost of what is still held.
    if let Some(rows) = v.as_array_mut() {
        for row in rows {
            let f = |k: &str| row.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
            let initial = f("size") * f("avgPrice");
            if let Some(obj) = row.as_object_mut() {
                obj.insert("initialValue".into(), serde_json::json!(initial));
            }
        }
    }
    Ok(Json(v))
}

/// Resolved/closed positions — `/v2/positions?status=CLOSED`, carrying
/// per-market `realizedPnl`. `timestamp` is the position's last event.
pub(crate) async fn get_closed_positions(
    State(s): State<Arc<AppState>>,
    Path(wallet): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let w = require_address(&wallet)?;
    let limit = q.limit.unwrap_or(100).min(500);
    // v1 spelled the default sort `REALIZEDPNL`; v2 rejects it.
    let sort_by = match q.sort_by.as_deref() {
        None | Some("REALIZEDPNL") => "REALIZED_PNL",
        Some(other) => other,
    };
    let dir = q.sort_direction.as_deref().unwrap_or("DESC");
    let path = format!(
        "positions?user={w}&status=CLOSED&limit={limit}&sort_by={}&sort_direction={}",
        enc(sort_by),
        enc(dir),
    );
    let mut v = rows_or_empty(fetch_v2(&s.gamma, &path, "closed-positions").await?);
    alias_rows(
        &mut v,
        &[
            ("tokenId", "asset"),
            ("totalSize", "totalBought"),
            ("currentPrice", "curPrice"),
            ("lastEventAt", "timestamp"),
        ],
    );
    Ok(Json(v))
}

/// On-chain trades for a wallet. `takerOnly=true` (default) returns only the
/// trades where this wallet was the taker — i.e. the actual order fills, not
/// the maker side of someone else's trade.
pub(crate) async fn get_trades(
    State(s): State<Arc<AppState>>,
    Path(wallet): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let w = require_address(&wallet)?;
    let limit = q.limit.unwrap_or(100).min(500);
    let taker = q.taker_only.unwrap_or(true);
    let path = format!("trades?user={w}&limit={limit}&taker_only={taker}");
    let mut v = rows_or_empty(fetch_v2(&s.gamma, &path, "trades").await?);
    alias_rows(&mut v, &[("tokenId", "asset")]);
    Ok(Json(v))
}

pub(crate) async fn get_activity(
    State(s): State<Arc<AppState>>,
    Path(wallet): Path<String>,
    Query(q): Query<ActivityQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let w = require_address(&wallet)?;
    let mut path = format!("activity?user={w}");
    if let Some(t) = q.kind.as_deref().filter(|t| !t.is_empty()) {
        path.push_str(&format!("&type={}", enc(t)));
    }
    path.push_str(&format!("&limit={}", q.limit.unwrap_or(100).min(500)));
    let mut v = rows_or_empty(fetch_v2(&s.gamma, &path, "activity").await?);
    alias_rows(&mut v, &[("tokenId", "asset")]);
    Ok(Json(v))
}

pub(crate) async fn get_value(
    State(s): State<Arc<AppState>>,
    Path(wallet): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let w = require_address(&wallet)?;
    // Upstream returns `{proxy_wallet, value}`; an unknown wallet is `null`.
    let raw = fetch_v2(&s.gamma, &format!("value?user={w}"), "value").await?;
    let value = raw.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
    Ok(Json(serde_json::json!({ "user": w, "value": value })))
}

/// P&L time-series — the data behind the profile-page chart. Each point is
/// `{ t: unix_secs, p: cumulative_pnl_usd }`. `p` is v2's `position_pnl`
/// (realized + unrealized on positions). Its last point equals the `pnl`
/// that `/v2/leaderboard` ranks by, so the chart and the leaderboard agree;
/// `economic_pnl` also counts rewards and other income and does not.
pub(crate) async fn get_pnl(
    State(s): State<Arc<AppState>>,
    Path(wallet): Path<String>,
    Query(q): Query<PnlQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let w = require_address(&wallet)?;
    let interval = match q.interval.as_deref() {
        Some("1d") => "1d",
        Some("1w") => "1w",
        Some("1m") => "1m",
        _ => "all",
    };
    let fidelity = match q.fidelity.as_deref() {
        Some("1h") => "1h",
        _ => "1d",
    };
    let path = format!("user-pnl?user={w}&interval={interval}&fidelity={fidelity}");
    let raw = fetch_v2(&s.gamma, &path, "pnl").await?;
    let points: Vec<serde_json::Value> = raw
        .get("points")
        .and_then(|p| p.as_array())
        .map(|pts| {
            pts.iter()
                .filter_map(|pt| {
                    let t = pt.get("timestamp")?.as_i64()?;
                    let p = ["positionPnl", "realizedPnl"]
                        .iter()
                        .find_map(|k| pt.get(*k).and_then(|v| v.as_f64()))?;
                    Some(serde_json::json!({ "t": t, "p": p }))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(serde_json::Value::Array(points)))
}

pub(crate) async fn get_holders(
    State(s): State<Arc<AppState>>,
    Path(condition_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cid = condition_id.trim();
    if !cid.starts_with("0x") {
        return Err(ApiError::BadRequest(format!(
            "'{condition_id}' is not a 0x condition id"
        )));
    }
    let cid = cid.to_string();
    let key = format!("pm:holders:{cid}");
    let path = format!("holders?condition={}&limit=100", enc(&cid));
    let v = cached(&s, &key, 60, async {
        // One group per outcome token: `{tokenId, holders: [...]}`.
        let mut v = rows_or_empty(fetch_v2(&s.gamma, &path, "holders").await?);
        alias_rows(&mut v, &[("tokenId", "token")]);
        Ok(v)
    })
    .await?;
    Ok(Json(v))
}

pub(crate) async fn get_leaderboard(
    State(s): State<Arc<AppState>>,
    Query(q): Query<LeaderboardQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let metric = match q.metric.as_deref() {
        Some("profit") => "profit",
        _ => "volume",
    };
    let window = match q.window.as_deref() {
        Some("7d") => "7d",
        Some("30d") => "30d",
        _ => "all",
    };
    let limit = q.limit.unwrap_or(20).min(100);
    let key = format!("pm:lb:{metric}:{window}:{limit}");
    let v = cached(&s, &key, 60, leaderboard(&s.gamma, metric, window, limit)).await?;
    Ok(Json(v))
}

/// `/v2/leaderboard`, reshaped to the retired lb-api rows:
/// `{proxyWallet, name, pseudonym, amount, profileImage}` where `amount` is
/// the ranked quantity (volume or P&L).
async fn leaderboard(
    http: &reqwest::Client,
    metric: &str,
    window: &str,
    limit: u32,
) -> Result<serde_json::Value, ApiError> {
    let (sort_by, amount_key) = match metric {
        "profit" => ("PNL", "pnl"),
        _ => ("VOLUME", "volume"),
    };
    let period = match window {
        "7d" => "week",
        "30d" => "month",
        _ => "all",
    };
    let path = format!("leaderboard?sort_by={sort_by}&time_period={period}&limit={limit}");
    let raw = rows_or_empty(fetch_v2(http, &path, "leaderboard").await?);
    let rows: Vec<serde_json::Value> = raw
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| {
                    let s = |k: &str| e.get(k).and_then(|v| v.as_str()).unwrap_or("");
                    serde_json::json!({
                        "proxyWallet": s("userId"),
                        "name": s("userName"),
                        "pseudonym": "",
                        "amount": e.get(amount_key).and_then(|v| v.as_f64()).unwrap_or(0.0),
                        "profileImage": s("profileImage"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(serde_json::Value::Array(rows))
}

pub(crate) async fn get_market(
    State(s): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let slug = slug.trim().to_string();
    if slug.is_empty() {
        return Err(ApiError::BadRequest("empty market slug".into()));
    }
    let key = format!("pm:market:{slug}");
    let url = format!("{GAMMA_API}/markets/slug/{}", enc(&slug));
    let v = cached(&s, &key, 30, fetch_json(&s.gamma, &url, "market")).await?;
    Ok(Json(v))
}

/// Resolve an arbitrary `:id` to the **proxy wallet** the data-api keys on.
///   - `0x…40hex`     → looked up via the public profile API. The address in a
///     `polymarket.com/@…` profile URL is usually the user's EOA / login
///     address, while positions/activity/value are stored under a *different*
///     proxy (Gnosis Safe) wallet. We map EOA→proxy here so pasting either one
///     works. If the profile lookup yields nothing, we fall back to using the
///     address verbatim. `source` is `"proxy"` or `"address"`.
///   - anything else  → treated as a username; best-effort match against the
///     volume leaderboard's `name`/`pseudonym` fields. No reliable public
///     handle→wallet endpoint exists, so this is intentionally limited.
pub(crate) async fn resolve(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = id.trim().trim_start_matches('@').to_string();
    if is_address(&id) {
        // Map EOA → proxy via the public profile endpoint. Best-effort: any
        // failure (network, no profile) falls back to the address as-is.
        let url = format!("{SITE_API}/profile/userData?address={}", id);
        if let Ok(body) = fetch_json(&s.gamma, &url, "profile userData").await {
            if let Some(proxy) = body
                .get("proxyWallet")
                .and_then(|v| v.as_str())
                .filter(|p| is_address(p))
            {
                return Ok(Json(serde_json::json!({
                    "wallet": proxy.to_lowercase(),
                    "source": "proxy",
                    "input": id.to_lowercase(),
                    "name": body.get("name").and_then(|v| v.as_str()),
                    "pseudonym": body.get("pseudonym").and_then(|v| v.as_str()),
                })));
            }
        }
        return Ok(Json(serde_json::json!({
            "wallet": id.to_lowercase(),
            "source": "address",
        })));
    }
    // Best-effort: scan a generous slice of the all-time volume leaderboard for
    // a case-insensitive name/pseudonym hit.
    let body = leaderboard(&s.gamma, "volume", "all", 500).await?;
    if let Some(arr) = body.as_array() {
        for e in arr {
            let hit = ["name", "pseudonym"]
                .iter()
                .filter_map(|k| e.get(*k).and_then(|v| v.as_str()))
                .any(|s| s.eq_ignore_ascii_case(&id));
            if hit {
                if let Some(w) = e.get("proxyWallet").and_then(|v| v.as_str()) {
                    return Ok(Json(serde_json::json!({
                        "wallet": w.to_lowercase(),
                        "source": "leaderboard",
                    })));
                }
            }
        }
    }
    Err(ApiError::NotFound(format!(
        "could not resolve '{id}' to a wallet — paste a 0x address"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn camelize_converts_nested_keys() {
        let v = camelize(json!({
            "proxy_wallet": "0x1",
            "holders": [{"outcome_index": 0, "profile_image_optimized": ""}],
            "already": 1
        }));
        assert_eq!(
            v,
            json!({
                "proxyWallet": "0x1",
                "holders": [{"outcomeIndex": 0, "profileImageOptimized": ""}],
                "already": 1
            })
        );
    }

    #[test]
    fn alias_rows_adds_v1_names_without_overwriting() {
        let mut v = json!([{"tokenId": "7", "size": 1.0, "currentSize": 2.0}]);
        alias_rows(&mut v, &[("tokenId", "asset"), ("currentSize", "size")]);
        assert_eq!(v[0]["asset"], "7");
        // `size` already existed, so it is kept.
        assert_eq!(v[0]["size"], 1.0);
    }

    #[test]
    fn null_listing_becomes_an_empty_array() {
        assert_eq!(rows_or_empty(json!(null)), json!([]));
        assert_eq!(rows_or_empty(json!([1])), json!([1]));
    }
}
