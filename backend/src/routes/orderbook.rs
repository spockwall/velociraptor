//! Handlers that read raw msgpack values out of Redis and return JSON:
//! `/health`, `/api/orderbook`, `/api/bba`, `/api/bbo`, `/api/snapshots`, `/api/trades`.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    response::Json,
};
use protocol::{Bba, BookTickerLatest, LastTradePrice, OrderbookSnapshot};
use redis_client::keys::RedisKey;
use serde::Deserialize;

use crate::error::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub(crate) struct LimitQuery {
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    20
}

pub(crate) async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true }))
}

pub(crate) async fn get_orderbook(
    State(s): State<Arc<AppState>>,
    Path((exchange, symbol)): Path<(String, String)>,
) -> Result<Json<OrderbookSnapshot>, ApiError> {
    let key = RedisKey::orderbook(&exchange, &symbol);
    let bytes = s
        .redis
        .get_raw(&key)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("no orderbook for {exchange}:{symbol}")))?;
    let snap: OrderbookSnapshot = rmp_serde::from_slice(&bytes)
        .map_err(|e| ApiError::Decode(format!("decode error: {e}")))?;
    Ok(Json(snap))
}

pub(crate) async fn get_bba(
    State(s): State<Arc<AppState>>,
    Path((exchange, symbol)): Path<(String, String)>,
) -> Result<Json<Bba>, ApiError> {
    let key = RedisKey::bba(&exchange, &symbol);
    let bytes = s
        .redis
        .get_raw(&key)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("no BBA for {exchange}:{symbol}")))?;
    let bba: Bba = rmp_serde::from_slice(&bytes)
        .map_err(|e| ApiError::Decode(format!("decode error: {e}")))?;
    Ok(Json(bba))
}

pub(crate) async fn get_bbo(
    State(s): State<Arc<AppState>>,
    Path((exchange, symbol)): Path<(String, String)>,
) -> Result<Json<BookTickerLatest>, ApiError> {
    let key = RedisKey::bbo(&exchange, &symbol);
    let bytes = s
        .redis
        .get_raw(&key)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("no book ticker for {exchange}:{symbol}")))?;
    let bbo: BookTickerLatest = rmp_serde::from_slice(&bytes)
        .map_err(|e| ApiError::Decode(format!("decode error: {e}")))?;
    Ok(Json(bbo))
}

pub(crate) async fn get_snapshots(
    State(s): State<Arc<AppState>>,
    Path((exchange, symbol)): Path<(String, String)>,
    Query(q): Query<LimitQuery>,
) -> Result<Json<Vec<OrderbookSnapshot>>, ApiError> {
    let key = RedisKey::snapshots(&exchange, &symbol);
    let stop = (q.limit as isize) - 1;
    let raw_list = s.redis.lrange_raw(&key, 0, stop).await;
    let snaps: Vec<OrderbookSnapshot> = raw_list
        .iter()
        .filter_map(|b| rmp_serde::from_slice(b).ok())
        .collect();
    Ok(Json(snaps))
}

pub(crate) async fn get_trades(
    State(s): State<Arc<AppState>>,
    Path((exchange, symbol)): Path<(String, String)>,
    Query(q): Query<LimitQuery>,
) -> Result<Json<Vec<LastTradePrice>>, ApiError> {
    let key = RedisKey::trades(&exchange, &symbol);
    let stop = (q.limit as isize) - 1;
    let raw_list = s.redis.lrange_raw(&key, 0, stop).await;
    let trades: Vec<LastTradePrice> = raw_list
        .iter()
        .filter_map(|b| rmp_serde::from_slice(b).ok())
        .collect();
    Ok(Json(trades))
}
