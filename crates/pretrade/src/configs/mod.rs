//! The structs `pretrade.yaml` deserialises into, one file each.
//!
//! - [`sync`]     — [`SyncConfig`] and [`StalePolicy`]
//! - [`exchange`] — [`ExchangePretrade`], one exchange's limits
//! - [`account`]  — [`AccountLimits`], exchange-wide
//! - [`limits`]   — [`PretradeLimits`], per symbol

pub mod account;
pub mod exchange;
pub mod limits;
pub mod sync;

pub use account::AccountLimits;
pub use exchange::ExchangePretrade;
pub use limits::PretradeLimits;
pub use sync::{StalePolicy, SyncConfig};

use crate::utils::Validate;
use protocol::ExchangeName;
use serde::Deserialize;
use std::collections::HashMap;

/// What happens to an order that breaks a rule.
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Refuse it.
    #[default]
    Enforce,
    /// Send it anyway and report the rule it broke. Everything else runs as
    /// in `Enforce`: orders are tracked and the exchange is reconciled, so
    /// the local state can be compared with the exchange without any order
    /// being held back.
    Observe,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PretradeConfig {
    /// Master switch. When false the executor skips the module entirely.
    pub enabled: bool,
    /// `enforce` (default) refuses orders that break a rule; `observe` lets
    /// them through and only reports. See [`Mode`].
    pub mode: Mode,
    /// Reconciliation of local order / balance / position state against the
    /// exchange.
    pub sync: SyncConfig,
    /// One entry per exchange. The key is an [`ExchangeName`], so a name
    /// that is not an exchange fails the load.
    ///
    /// While `enabled` is true, every exchange the executor trades on must
    /// have an entry ([`ensure_covers`](Self::ensure_covers)). To trade an
    /// exchange with no limits, give it an empty entry:
    ///
    /// ```yaml
    /// exchanges:
    ///   polymarket:
    ///     default: { max_qty: 100 }
    ///   kalshi: {}        # listed on purpose, nothing enforced
    /// ```
    pub exchanges: HashMap<ExchangeName, ExchangePretrade>,
}

impl PretradeConfig {
    /// Parse and validate a `pretrade.yaml` document.
    pub fn from_yaml(text: &str) -> Result<Self, String> {
        let cfg: PretradeConfig = serde_yaml::from_str(text).map_err(|e| e.to_string())?;
        cfg.validate("")?;
        Ok(cfg)
    }

    /// The exchanges in `trading` that have no entry under `exchanges`,
    /// sorted by name. Empty when the module is disabled: nothing is checked
    /// then, so nothing is missing.
    pub fn uncovered(&self, trading: &[ExchangeName]) -> Vec<ExchangeName> {
        if !self.enabled {
            return Vec::new();
        }
        let mut missing: Vec<ExchangeName> = trading
            .iter()
            .copied()
            .filter(|ex| !self.exchanges.contains_key(ex))
            .collect();
        missing.sort_by_key(|ex| ex.to_str());
        missing.dedup();
        missing
    }

    /// Fail when an exchange the caller trades on has no entry.
    ///
    /// The executor calls this with the exchanges it holds a client for,
    /// when it loads the file. An exchange left out of an enabled config
    /// would otherwise trade with no limits at all, which is
    /// indistinguishable from a typo; an entry that sets no limits
    /// (`kalshi: {}`) states the same thing on purpose.
    ///
    /// # Errors
    ///
    /// Names the exchanges without an entry. The fix is one of:
    ///
    /// - add limits for the exchange under `exchanges`;
    /// - add an empty entry (`kalshi: {}`) to trade it with no limits;
    /// - set `enabled: false` to switch every limit off.
    pub fn ensure_covers(&self, trading: &[ExchangeName]) -> Result<(), String> {
        let missing = self.uncovered(trading);
        if missing.is_empty() {
            return Ok(());
        }
        let names: Vec<&str> = missing.iter().map(|ex| ex.to_str()).collect();
        Err(format!(
            "exchanges: no entry for {}; every exchange the executor trades on needs one (`{}: {{}}` applies no limits)",
            names.join(", "),
            names[0]
        ))
    }

    /// Effective per-symbol limits for `(exchange, symbol)`:
    ///   - exchange has a symbol override → exchange.default ⊕ symbol override
    ///   - exchange present, no symbol override → exchange.default
    ///   - exchange absent → `None`
    pub fn resolve(&self, exchange: ExchangeName, symbol: &str) -> Option<PretradeLimits> {
        self.exchanges.get(&exchange).map(|ex| ex.resolve(symbol))
    }

    /// Account-wide limits for `exchange`, if it is configured.
    pub fn account(&self, exchange: ExchangeName) -> Option<&AccountLimits> {
        self.exchanges.get(&exchange).map(|e| &e.account)
    }

    /// True when any symbol scope on `exchange` limits positions, or the
    /// account limits exposure: the reconcile task must then read positions.
    pub fn needs_positions(&self, exchange: ExchangeName) -> bool {
        self.exchanges
            .get(&exchange)
            .is_some_and(ExchangePretrade::needs_positions)
    }
}

impl Validate for PretradeConfig {
    /// Validates `sync` and every exchange. This is the document root, so
    /// `at` is ignored.
    fn validate(&self, _at: &str) -> Result<(), String> {
        self.sync.validate("sync")?;
        for (name, ex) in &self.exchanges {
            ex.validate(&format!("exchanges.{name}"))?;
        }
        Ok(())
    }
}
