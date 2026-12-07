//! Everything configured for one exchange.

use std::collections::HashMap;

use serde::Deserialize;

use super::{AccountLimits, PretradeLimits};
use crate::utils::Validate;

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ExchangePretrade {
    /// Limits over the whole account on this exchange.
    pub account: AccountLimits,
    /// Applied to any symbol on this exchange without an explicit override.
    pub default: PretradeLimits,
    /// Per-symbol overrides, keyed by the order's `symbol` exactly as it
    /// arrives in `PlaceOne.symbol` (token id / ticker).
    pub symbols: HashMap<String, PretradeLimits>,
}

impl ExchangePretrade {
    /// Limits for `symbol`: its override merged over `default`, or `default`
    /// alone when it has none.
    pub fn resolve(&self, symbol: &str) -> PretradeLimits {
        match self.symbols.get(symbol) {
            Some(sym) => self.default.merged_with(sym),
            None => self.default.clone(),
        }
    }

    /// True when any scope limits positions or the account limits exposure.
    pub fn needs_positions(&self) -> bool {
        self.account.max_exposure.is_some()
            || self.default.max_position.is_some()
            || self.symbols.values().any(|s| s.max_position.is_some())
    }
}

impl Validate for ExchangePretrade {
    /// Validates `account`, `default` and every entry of `symbols`; a symbol
    /// key must be non-empty and free of surrounding whitespace.
    fn validate(&self, at: &str) -> Result<(), String> {
        self.account.validate(&format!("{at}.account"))?;
        self.default.validate(&format!("{at}.default"))?;
        for (sym, l) in &self.symbols {
            // A padded or empty key can never equal an order's symbol, so
            // the override would silently never apply.
            if sym.is_empty() || sym.trim() != sym {
                return Err(format!(
                    "{at}.symbols: key {sym:?} is empty or has surrounding whitespace"
                ));
            }
            l.validate(&format!("{at}.symbols.{sym}"))?;
        }
        Ok(())
    }
}
