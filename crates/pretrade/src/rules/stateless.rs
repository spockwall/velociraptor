//! Rules that depend only on the order and, for the price check, a
//! reference price.

use protocol::orders::{OrderKind, PlaceOne, Side, Tif};

use super::{ensure, OrderSize, ReferencePrice, Rejection};
use crate::configs::PretradeLimits;
use crate::utils::listed;

/// Every stateless rule, in order; the first failure wins.
pub fn check(
    limits: &PretradeLimits,
    p: &PlaceOne,
    size: OrderSize,
    reference: Option<ReferencePrice>,
) -> Result<(), Rejection> {
    allowed_sides(limits, p)?;
    allowed_kinds(limits, p)?;
    allowed_tifs(limits, p)?;
    qty_bounds(limits, p)?;
    max_notional(limits, size)?;
    price_bounds(limits, p)?;
    price_sanity(limits, p, reference)
}

pub fn allowed_sides(limits: &PretradeLimits, p: &PlaceOne) -> Result<(), Rejection> {
    let side = match p.side {
        Side::Buy => "buy",
        Side::Sell => "sell",
    };
    ensure(listed(&limits.allowed_sides, side), "allowed_sides", || {
        format!("side {side} is not allowed")
    })
}

pub fn allowed_kinds(limits: &PretradeLimits, p: &PlaceOne) -> Result<(), Rejection> {
    let kind = match p.kind {
        OrderKind::Limit => "limit",
        OrderKind::Market => "market",
    };
    ensure(listed(&limits.allowed_kinds, kind), "allowed_kinds", || {
        format!("{kind} orders are not allowed")
    })
}

pub fn allowed_tifs(limits: &PretradeLimits, p: &PlaceOne) -> Result<(), Rejection> {
    let tif = match p.tif {
        Tif::Gtc => "GTC",
        Tif::Gtd => "GTD",
        Tif::Ioc => "IOC",
        Tif::Fok => "FOK",
    };
    ensure(listed(&limits.allowed_tifs, tif), "allowed_tifs", || {
        format!("tif {tif} is not allowed")
    })
}

/// `qty` must be a positive number within `min_qty ..= max_qty`.
pub fn qty_bounds(limits: &PretradeLimits, p: &PlaceOne) -> Result<(), Rejection> {
    let qty = p.qty;
    ensure(qty.is_finite() && qty > 0.0, "qty_bounds", || {
        format!("qty {qty} is not positive")
    })?;
    ensure(
        limits.min_qty.is_none_or(|min| qty >= min),
        "qty_bounds",
        || format!("qty {qty} below min {}", limits.min_qty.unwrap_or_default()),
    )?;
    ensure(
        limits.max_qty.is_none_or(|max| qty <= max),
        "qty_bounds",
        || format!("qty {qty} above max {}", limits.max_qty.unwrap_or_default()),
    )
}

pub fn max_notional(limits: &PretradeLimits, size: OrderSize) -> Result<(), Rejection> {
    let Some(max) = limits.max_notional else {
        return Ok(());
    };
    ensure(size.notional <= max, "max_notional", || {
        format!("notional {:.4} above max {max}", size.notional)
    })
}

/// A limit price must lie within `min_px ..= max_px`. A market order has
/// no limit price and passes.
pub fn price_bounds(limits: &PretradeLimits, p: &PlaceOne) -> Result<(), Rejection> {
    if p.kind != OrderKind::Limit {
        return Ok(());
    }
    let px = p.px;
    ensure(
        limits.min_px.is_none_or(|min| px >= min),
        "price_bounds",
        || format!("price {px} below min {}", limits.min_px.unwrap_or_default()),
    )?;
    ensure(
        limits.max_px.is_none_or(|max| px <= max),
        "price_bounds",
        || format!("price {px} above max {}", limits.max_px.unwrap_or_default()),
    )
}

/// A limit price must be within `price_ref_max_deviation_pct` of the
/// reference price. Without a usable reference (none, or older than
/// `price_ref_max_age_ms`) the order passes unless `price_ref_required`.
pub fn price_sanity(
    limits: &PretradeLimits,
    p: &PlaceOne,
    reference: Option<ReferencePrice>,
) -> Result<(), Rejection> {
    let Some(max_pct) = limits.price_ref_max_deviation_pct else {
        return Ok(());
    };
    if p.kind != OrderKind::Limit {
        return Ok(());
    }
    let fresh = |r: &ReferencePrice| {
        limits
            .price_ref_max_age_ms
            .is_none_or(|max| r.age_ms <= max)
    };
    match reference.filter(|r| r.px > 0.0 && fresh(r)) {
        Some(r) => {
            let dev = (p.px - r.px).abs() / r.px * 100.0;
            ensure(dev <= max_pct, "price_sanity", || {
                format!(
                    "price {} deviates {dev:.2}% from reference {} (max {max_pct}%)",
                    p.px, r.px
                )
            })
        }
        None => ensure(
            limits.price_ref_required != Some(true),
            "price_sanity",
            || match reference {
                Some(r) => format!("reference price is {} ms old", r.age_ms),
                None => "no reference price".to_string(),
            },
        ),
    }
}
