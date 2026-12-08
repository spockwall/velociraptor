//! The reference price the price rules and the exposure marks use.

use ::pretrade::rules::ReferencePrice;
use protocol::Bba;
use redis_client::keys::RedisKey;
use redis_client::RedisHandle;

/// Mid price and its age from `bba:{exchange}:{symbol}`. Any Redis or
/// decode error is "no reference".
pub(crate) async fn reference_price(
    redis: Option<&RedisHandle>,
    exchange: &str,
    symbol: &str,
) -> Option<ReferencePrice> {
    let bytes = redis?.get_raw(&RedisKey::bba(exchange, symbol)).await?;
    let bba: Bba = rmp_serde::from_slice(&bytes).ok()?;
    let px = match (bba.best_bid, bba.best_ask) {
        (Some((bid, _)), Some((ask, _))) => (bid + ask) / 2.0,
        (Some((bid, _)), None) => bid,
        (None, Some((ask, _))) => ask,
        (None, None) => return None,
    };
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let age_ms = ((now_ns - bba.recv_timestamp).max(0) / 1_000_000) as u64;
    Some(ReferencePrice { px, age_ms })
}
