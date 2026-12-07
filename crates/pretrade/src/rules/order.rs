//! What an order amounts to, in the two numbers the limits are written in.

use protocol::orders::{OrderKind, PlaceOne, Side, Tif};
use protocol::ExchangeName;

/// An order's size: shares, and the collateral they stand for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrderSize {
    pub shares: f64,
    pub notional: f64,
}

/// A reference (mid) price and how old it is, for the fat-finger rule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReferencePrice {
    pub px: f64,
    pub age_ms: u64,
}

/// Shares and collateral an order stands for.
///
/// - Limit: `qty` shares at `px`. For an immediate (IOC/FOK) limit BUY on
///   Polymarket `px * qty` is the amount the exchange may spend, so the
///   notional is exact while the share count is a lower bound.
/// - Polymarket market BUY: `qty` is collateral. Shares follow from `px`,
///   else the reference price, else the lowest price (0.01), which
///   overstates them.
/// - Other market orders: `qty` shares, valued at `px`, else the reference
///   price, else 1.0.
pub fn size_order(ex: ExchangeName, p: &PlaceOne, reference: Option<f64>) -> OrderSize {
    let known = |px: f64| (px > 0.0).then_some(px);
    match (p.kind, ex, p.side) {
        (OrderKind::Limit, _, _) => OrderSize {
            shares: p.qty,
            notional: p.px * p.qty,
        },
        (OrderKind::Market, ExchangeName::Polymarket, Side::Buy) => {
            let px = known(p.px).or(reference.and_then(known)).unwrap_or(0.01);
            OrderSize {
                shares: p.qty / px,
                notional: p.qty,
            }
        }
        (OrderKind::Market, _, _) => {
            let px = known(p.px).or(reference.and_then(known)).unwrap_or(1.0);
            OrderSize {
                shares: p.qty,
                notional: p.qty * px,
            }
        }
    }
}

/// True for a time-in-force that can leave the order on the book.
pub fn rests(p: &PlaceOne) -> bool {
    p.kind == OrderKind::Limit && matches!(p.tif, Tif::Gtc | Tif::Gtd)
}
