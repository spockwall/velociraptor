//! Rules on orders, positions and balance. Each one takes its limit, the
//! figure the [`LocalState`](crate::state::LocalState) holds *before* the order is
//! reserved, and what the order adds.

use protocol::orders::{PlaceOne, Side};
use protocol::ExchangeName;

use super::{ensure_stateful, rests, OrderSize, Rejection};
use crate::configs::{AccountLimits, PretradeLimits};
use crate::state::LocalState;

/// Tolerance for sums of floats sitting exactly on a limit.
const EPS: f64 = 1e-9;

/// True when any stateful rule is configured for this order's scope.
pub fn any(limits: &PretradeLimits, account: &AccountLimits) -> bool {
    limits.max_open_orders.is_some()
        || limits.max_open_notional.is_some()
        || limits.max_position.is_some()
        || account.max_open_orders.is_some()
        || account.max_open_notional.is_some()
        || account.max_exposure.is_some()
        || account.min_free_balance.is_some()
        || account.max_daily_spend.is_some()
}

/// Every stateful rule, in order; the first failure wins. Reads the
/// figures off `local` and hands them to the rules below. `day` is the Unix
/// day of the spend counter.
///
/// The open-order rules apply to orders that can rest; the others bound
/// what BUYs can cost or accumulate, and a SELL only reduces both.
pub fn check(
    local: &mut LocalState,
    ex: ExchangeName,
    limits: &PretradeLimits,
    account: &AccountLimits,
    day: i64,
    p: &PlaceOne,
    size: OrderSize,
) -> Result<(), Rejection> {
    let symbol = p.symbol.as_str();
    if rests(p) {
        open_orders(
            "max_open_orders",
            "symbol",
            limits.max_open_orders,
            local.open_count(ex, Some(symbol)),
        )?;
        open_orders(
            "account_max_open_orders",
            "exchange",
            account.max_open_orders,
            local.open_count(ex, None),
        )?;
        open_notional(
            "max_open_notional",
            "symbol",
            limits.max_open_notional,
            local.open_notional(ex, Some(symbol)),
            size.notional,
        )?;
        open_notional(
            "account_max_open_notional",
            "exchange",
            account.max_open_notional,
            local.open_notional(ex, None),
            size.notional,
        )?;
    }
    if p.side != Side::Buy {
        return Ok(());
    }
    max_position(
        limits.max_position,
        local.held(ex, symbol),
        local.buy_pending_shares(ex, symbol),
        size.shares,
    )?;
    max_exposure(account.max_exposure, local.exposure(ex), size.notional)?;
    min_free_balance(
        account.min_free_balance,
        local.available_balance(ex),
        size.notional,
    )?;
    max_daily_spend(
        account.max_daily_spend,
        local.spent(ex, day),
        local.buy_commitment(ex),
        size.notional,
    )
}

/// At most `max` resting orders in `scope` (`"symbol"` or `"exchange"`);
/// `open` is the count before this order.
pub fn open_orders(
    rule: &'static str,
    scope: &str,
    max: Option<u32>,
    open: u32,
) -> Result<(), Rejection> {
    let Some(max) = max else { return Ok(()) };
    ensure_stateful(open < max, rule, || {
        format!("{open} open orders on the {scope}, max {max}")
    })
}

/// Remaining notional of resting orders in `scope`, plus this order's.
pub fn open_notional(
    rule: &'static str,
    scope: &str,
    max: Option<f64>,
    open: f64,
    add: f64,
) -> Result<(), Rejection> {
    let Some(max) = max else { return Ok(()) };
    ensure_stateful(open + add <= max + EPS, rule, || {
        format!("open notional on the {scope} {open:.4} + {add:.4} above max {max}")
    })
}

/// Shares held, plus what open BUYs can still acquire, plus this order's.
pub fn max_position(max: Option<f64>, held: f64, pending: f64, add: f64) -> Result<(), Rejection> {
    let Some(max) = max else { return Ok(()) };
    ensure_stateful(held + pending + add <= max + EPS, "max_position", || {
        format!("position {held:.4} + open buys {pending:.4} + {add:.4} above max {max}")
    })
}

/// Positions at their marks plus open BUYs, plus this order's notional.
pub fn max_exposure(max: Option<f64>, exposure: f64, add: f64) -> Result<(), Rejection> {
    let Some(max) = max else { return Ok(()) };
    ensure_stateful(exposure + add <= max + EPS, "max_exposure", || {
        format!("exposure {exposure:.4} + {add:.4} above max {max}")
    })
}

/// Collateral left after this order must not fall below `min`. An unknown
/// balance (`available` is `None`) refuses.
pub fn min_free_balance(
    min: Option<f64>,
    available: Option<f64>,
    spend: f64,
) -> Result<(), Rejection> {
    let Some(min) = min else { return Ok(()) };
    let Some(avail) = available else {
        return Err(Rejection::new(
            "min_free_balance",
            "balance is not known".to_string(),
            true,
        ));
    };
    ensure_stateful(avail - spend >= min - EPS, "min_free_balance", || {
        format!("available {avail:.4} - {spend:.4} would fall below min {min}")
    })
}

/// BUY collateral spent today, plus what open BUYs can still spend, plus
/// this order's notional.
pub fn max_daily_spend(
    max: Option<f64>,
    spent: f64,
    committed: f64,
    add: f64,
) -> Result<(), Rejection> {
    let Some(max) = max else { return Ok(()) };
    ensure_stateful(
        spent + committed + add <= max + EPS,
        "max_daily_spend",
        || format!("spent today {spent:.4} + open buys {committed:.4} + {add:.4} above max {max}"),
    )
}
