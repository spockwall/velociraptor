//! How the executor keeps its picture of an exchange account up to date.

use serde::Deserialize;

use crate::utils::Validate;

#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StalePolicy {
    /// Refuse orders that need exchange state while that state is stale.
    #[default]
    Reject,
    /// Evaluate against the last known state however old it is.
    Allow,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct SyncConfig {
    /// When false no reconcile task runs and stateful rules use only what
    /// the executor saw in its own requests and acks.
    pub enabled: bool,
    /// Seconds between reconcile rounds.
    pub interval_secs: u64,
    /// A snapshot older than this makes the exchange state stale.
    pub max_staleness_secs: u64,
    pub on_stale: StalePolicy,
    /// How long an order with an unknown outcome (timeout, 5xx) keeps its
    /// reservation before a snapshot that does not contain it releases it.
    pub unknown_grace_secs: u64,
    /// How long after a fill the exchange may still report the old balance
    /// and position; fills younger than this stay counted locally.
    pub fill_settle_secs: u64,
    /// Reconcile once before letting a stateful rule reject an order.
    pub sync_before_reject: bool,
    /// ZMQ endpoint publishing user-channel events (the orderbook server's
    /// user PUB socket, e.g. `tcp://127.0.0.1:5559`). When set, order events
    /// release finished orders without waiting for the next round. Read at
    /// start-up only.
    pub user_events_endpoint: Option<String>,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 5,
            max_staleness_secs: 15,
            on_stale: StalePolicy::Reject,
            unknown_grace_secs: 10,
            fill_settle_secs: 3,
            sync_before_reject: true,
            user_events_endpoint: None,
        }
    }
}

impl Validate for SyncConfig {
    /// `interval_secs` must be at least 1, and `max_staleness_secs` must not
    /// be below it (every snapshot would otherwise count as stale).
    fn validate(&self, at: &str) -> Result<(), String> {
        if self.interval_secs == 0 {
            return Err(format!("{at}.interval_secs: must be at least 1"));
        }
        if self.max_staleness_secs < self.interval_secs {
            return Err(format!(
                "{at}.max_staleness_secs {} is below {at}.interval_secs {}: every snapshot would be stale",
                self.max_staleness_secs, self.interval_secs
            ));
        }
        Ok(())
    }
}
