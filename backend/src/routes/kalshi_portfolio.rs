//! Kalshi portfolio proxy — signs read-only portfolio requests with the
//! backend's Kalshi credentials (RSA-PSS over `timestamp + method + path`)
//! and forwards Kalshi's JSON verbatim to the frontend.
//!
//! `GET /api/kalshi/portfolio/:section[?query]` — `section` is one of the
//! whitelist below; the query string is passed through untouched (Kalshi's
//! signature covers only the bare path, so forwarding the query is
//! signature-safe).

use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::response::Json;
use endpoints::kalshi::kalshi as kalshi_ep;
use serde_json::Value;

use crate::error::ApiError;
use crate::state::AppState;

/// section slug (URL-facing) → Kalshi portfolio path.
const SECTIONS: &[(&str, &str)] = &[
    ("balance", "/portfolio/balance"),
    ("fills", "/portfolio/fills"),
    ("positions", "/portfolio/positions"),
    ("settlements", "/portfolio/settlements"),
    ("deposits", "/portfolio/deposits"),
    ("withdrawals", "/portfolio/withdrawals"),
    ("target-allocation", "/portfolio/target_balance_allocation"),
];

pub async fn get_portfolio(
    State(state): State<Arc<AppState>>,
    Path(section): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let (_, path) = SECTIONS
        .iter()
        .find(|(slug, _)| *slug == section)
        .ok_or_else(|| ApiError::NotFound(format!("unknown portfolio section '{section}'")))?;

    let Some(creds) = state.kalshi.as_ref() else {
        return Err(ApiError::Unavailable(
            "kalshi credentials not configured on backend".into(),
        ));
    };

    // The signature covers `{ts}{method}{path-with-prefix}` — never the query.
    let key = creds
        .signing_key()
        .map_err(|e| ApiError::Decode(format!("kalshi signing key: {e}")))?;
    let headers = creds.build_headers(&key, "GET", &kalshi_ep::endpoints::sign_path(path));

    let mut url = format!("{}{}", kalshi_ep::BASE_URL, path);
    if let Some(q) = query.as_deref().filter(|q| !q.is_empty()) {
        url = format!("{url}?{q}");
    }

    let mut req = state.gamma.get(&url);
    for (name, value) in headers {
        req = req.header(name, value);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| ApiError::Network(format!("kalshi request failed: {e}")))?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| ApiError::Decode(format!("kalshi response decode: {e}")))?;

    if !status.is_success() {
        return Err(ApiError::Network(format!("kalshi {status}: {body}")));
    }
    Ok(Json(body))
}
