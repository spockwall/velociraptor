//! Limits for one symbol.

use serde::Deserialize;

use crate::utils::checks::{non_negative, one_of, ordered};
use crate::utils::Validate;

/// Per-symbol limits. `None` disables the rule.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PretradeLimits {
    pub min_qty: Option<f64>,
    pub max_qty: Option<f64>,
    /// Ceiling on one order's notional.
    pub max_notional: Option<f64>,
    /// Price floor / ceiling for limit orders.
    pub min_px: Option<f64>,
    pub max_px: Option<f64>,
    /// Any of `buy`, `sell`.
    pub allowed_sides: Option<Vec<String>>,
    /// Any of `limit`, `market`.
    pub allowed_kinds: Option<Vec<String>>,
    /// Any of `GTC`, `GTD`, `IOC`, `FOK`.
    pub allowed_tifs: Option<Vec<String>>,
    /// Reject when `|px - reference| / reference * 100` exceeds this.
    pub price_ref_max_deviation_pct: Option<f64>,
    /// Reject a limit order when no usable reference price exists
    /// (default: let it through).
    pub price_ref_required: Option<bool>,
    /// A reference price older than this is treated as missing.
    pub price_ref_max_age_ms: Option<u64>,
    /// Orders submitted on the symbol in the last rolling minute.
    pub max_orders_per_min: Option<u32>,
    /// Orders resting on the book for the symbol.
    pub max_open_orders: Option<u32>,
    /// Remaining notional of resting orders on the symbol.
    pub max_open_notional: Option<f64>,
    /// Shares held plus shares open BUYs can still acquire.
    pub max_position: Option<f64>,
}

impl PretradeLimits {
    /// Overlay `over` on top of `self`, field by field: any field set in
    /// `over` wins; unset fields fall back to `self`.
    pub fn merged_with(&self, over: &PretradeLimits) -> PretradeLimits {
        PretradeLimits {
            min_qty: over.min_qty.or(self.min_qty),
            max_qty: over.max_qty.or(self.max_qty),
            max_notional: over.max_notional.or(self.max_notional),
            min_px: over.min_px.or(self.min_px),
            max_px: over.max_px.or(self.max_px),
            allowed_sides: over.allowed_sides.clone().or(self.allowed_sides.clone()),
            allowed_kinds: over.allowed_kinds.clone().or(self.allowed_kinds.clone()),
            allowed_tifs: over.allowed_tifs.clone().or(self.allowed_tifs.clone()),
            price_ref_max_deviation_pct: over
                .price_ref_max_deviation_pct
                .or(self.price_ref_max_deviation_pct),
            price_ref_required: over.price_ref_required.or(self.price_ref_required),
            price_ref_max_age_ms: over.price_ref_max_age_ms.or(self.price_ref_max_age_ms),
            max_orders_per_min: over.max_orders_per_min.or(self.max_orders_per_min),
            max_open_orders: over.max_open_orders.or(self.max_open_orders),
            max_open_notional: over.max_open_notional.or(self.max_open_notional),
            max_position: over.max_position.or(self.max_position),
        }
    }
}

impl Validate for PretradeLimits {
    /// Numeric limits must be non-negative, `min_qty` / `min_px` must not
    /// exceed `max_qty` / `max_px`, and the `allowed_*` lists may only name
    /// known sides, order kinds and time-in-force values.
    fn validate(&self, at: &str) -> Result<(), String> {
        for (name, v) in [
            ("min_qty", self.min_qty),
            ("max_qty", self.max_qty),
            ("max_notional", self.max_notional),
            ("min_px", self.min_px),
            ("max_px", self.max_px),
            (
                "price_ref_max_deviation_pct",
                self.price_ref_max_deviation_pct,
            ),
            ("max_open_notional", self.max_open_notional),
            ("max_position", self.max_position),
        ] {
            non_negative(at, name, v)?;
        }
        ordered(at, "min_qty", self.min_qty, "max_qty", self.max_qty)?;
        ordered(at, "min_px", self.min_px, "max_px", self.max_px)?;
        one_of(at, "allowed_sides", &self.allowed_sides, &["buy", "sell"])?;
        one_of(
            at,
            "allowed_kinds",
            &self.allowed_kinds,
            &["limit", "market"],
        )?;
        one_of(
            at,
            "allowed_tifs",
            &self.allowed_tifs,
            &["gtc", "gtd", "ioc", "fok"],
        )
    }
}
