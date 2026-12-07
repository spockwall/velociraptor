//! Rules on what was submitted in the last rolling minute. The counts come
//! from [`LocalState::record_rate`](crate::state::LocalState::record_rate) and include
//! the order being checked.

use super::{ensure, Rejection};
use crate::configs::{AccountLimits, PretradeLimits};
use crate::state::Rates;

/// Every rate rule, in order; the first failure wins.
pub fn check(limits: &PretradeLimits, account: &AccountLimits, r: Rates) -> Result<(), Rejection> {
    symbol_orders(limits.max_orders_per_min, r.symbol_orders)?;
    account_orders(account.max_orders_per_min, r.account_orders)?;
    account_notional(account.max_notional_per_min, r.account_notional)
}

pub fn symbol_orders(max: Option<u32>, orders: u32) -> Result<(), Rejection> {
    ensure(max.is_none_or(|max| orders <= max), "rate_limit", || {
        format!(
            "{orders} orders on the symbol in 60s exceeds max {}",
            max.unwrap_or_default()
        )
    })
}

pub fn account_orders(max: Option<u32>, orders: u32) -> Result<(), Rejection> {
    ensure(
        max.is_none_or(|max| orders <= max),
        "account_rate_limit",
        || {
            format!(
                "{orders} orders on the exchange in 60s exceeds max {}",
                max.unwrap_or_default()
            )
        },
    )
}

pub fn account_notional(max: Option<f64>, notional: f64) -> Result<(), Rejection> {
    ensure(
        max.is_none_or(|max| notional <= max),
        "account_notional_rate",
        || {
            format!(
                "notional {notional:.4} on the exchange in 60s exceeds max {}",
                max.unwrap_or_default()
            )
        },
    )
}
