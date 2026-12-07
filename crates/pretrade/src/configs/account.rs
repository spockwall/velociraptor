//! Limits over a whole exchange account.

use serde::Deserialize;

use crate::utils::checks::non_negative;
use crate::utils::Validate;

/// Exchange-wide limits. `None` disables the rule.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AccountLimits {
    /// Orders submitted on the exchange in the last rolling minute.
    pub max_orders_per_min: Option<u32>,
    /// Notional submitted on the exchange in the last rolling minute.
    pub max_notional_per_min: Option<f64>,
    /// Orders resting on the book across all symbols.
    pub max_open_orders: Option<u32>,
    /// Remaining notional of resting orders across all symbols.
    pub max_open_notional: Option<f64>,
    /// Value of held positions plus the collateral open BUYs can still spend.
    pub max_exposure: Option<f64>,
    /// Collateral that must stay available after the order.
    pub min_free_balance: Option<f64>,
    /// Collateral spent on BUYs since 00:00 UTC, counting what open BUYs
    /// can still spend.
    pub max_daily_spend: Option<f64>,
}

impl Validate for AccountLimits {
    /// Every monetary limit must be a non-negative number.
    fn validate(&self, at: &str) -> Result<(), String> {
        for (name, v) in [
            ("max_notional_per_min", self.max_notional_per_min),
            ("max_open_notional", self.max_open_notional),
            ("max_exposure", self.max_exposure),
            ("min_free_balance", self.min_free_balance),
            ("max_daily_spend", self.max_daily_spend),
        ] {
            non_negative(at, name, v)?;
        }
        Ok(())
    }
}

impl AccountLimits {
    /// True when a rule needs the exchange's collateral balance.
    pub fn needs_balance(&self) -> bool {
        self.min_free_balance.is_some()
    }
}
