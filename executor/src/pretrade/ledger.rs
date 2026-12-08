//! The state the gate and the account sync share: the active config and
//! the local state.

use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use ::pretrade::{LocalState, PretradeConfig};
use protocol::ExchangeName;

use crate::ops::Metrics;

/// The active [`PretradeConfig`] and the one [`LocalState`], each behind its own
/// lock.
///
/// The gate ([`Pretrade`](super::Pretrade)) writes what the executor itself
/// did; the account sync ([`AccountSync`](super::AccountSync))
/// writes what the exchange reports. Both go through [`local`](Self::local),
/// so a check and the reservation it leads to are one step under one lock.
pub struct Ledger {
    config: RwLock<Arc<PretradeConfig>>,
    local: Mutex<LocalState>,
    metrics: Arc<Metrics>,
}

impl Ledger {
    pub fn new(metrics: Arc<Metrics>) -> Self {
        Self {
            config: RwLock::new(Arc::new(PretradeConfig::default())),
            local: Mutex::new(LocalState::default()),
            metrics,
        }
    }

    pub fn config(&self) -> Arc<PretradeConfig> {
        self.config.read().expect("pretrade lock poisoned").clone()
    }

    /// Replace the active limits. The local state is kept.
    pub fn set_config(&self, cfg: PretradeConfig) {
        *self.config.write().expect("pretrade lock poisoned") = Arc::new(cfg);
    }

    /// Lock the local state. Hold the guard only for in-memory work, never across
    /// an `await`.
    pub fn local(&self) -> MutexGuard<'_, LocalState> {
        self.local.lock().expect("pretrade state poisoned")
    }

    /// Export the order counts and balance of `ex` as metrics.
    pub fn publish(&self, local: &LocalState, ex: ExchangeName) {
        let (pending, live, unknown) = local.state_counts(ex);
        let m = &self.metrics.pretrade_orders;
        m.with_label_values(&[ex.to_str(), "pending"]).set(pending);
        m.with_label_values(&[ex.to_str(), "live"]).set(live);
        m.with_label_values(&[ex.to_str(), "unknown"]).set(unknown);
        if let Some(b) = local.account(ex).and_then(|a| a.balance) {
            self.metrics
                .pretrade_balance
                .with_label_values(&[ex.to_str()])
                .set(b);
        }
    }
}
