//! Keeping the local state in step with the exchange.
//!
//! The gate records what the executor itself did (orders it sent, the acks
//! it got). That record drifts: orders fill later, get cancelled elsewhere,
//! or were sent by a request that never answered. This module is everything
//! that reads the exchange and corrects the record:
//!
//! ```text
//!   reconcile round  ── every `sync.interval_secs`: read the account
//!                       (AccountSource) and merge the snapshot into the local
//!                       state
//!   user events      ── order events from the user channel release or fill
//!                       an order without waiting for the next round
//! ```
//!
//! | file         | I/O  | content                                              |
//! |--------------|------|------------------------------------------------------|
//! | [`source`]   | —    | [`AccountSource`]: what is read from an exchange     |
//! | [`round`]    | REST | one reconcile round, the loop, the follow-up look-ups |
//! | [`snapshot`] | none | how a round's snapshot is merged into the local state|
//! | [`feed`]     | ZMQ  | the user-event subscriber                            |
//! | [`events`]   | none | how one user event is applied to the local state     |
//!
//! The gate only reads the result. It calls in three places: [`covers`]
//! (is this exchange reconciled), [`sync_newer_than`] (one extra round before a
//! stateful refusal) and [`look_up_later`] (ids a cancel reported as
//! already gone).
//!
//! [`covers`]: AccountSync::covers
//! [`sync_newer_than`]: AccountSync::sync_newer_than
//! [`look_up_later`]: AccountSync::look_up_later

pub mod events;
mod feed;
mod round;
pub mod snapshot;
pub mod source;

use super::Ledger;
use crate::ops::{AuditSink, Metrics};
use ::pretrade::PretradeConfig;
use protocol::ExchangeName;
use redis_client::RedisHandle;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub use events::{apply_order_event, Effect, OrderEvent};
pub use snapshot::{apply_snapshot, Applied, Gone, Snapshot, Timing};
pub use source::{AccountSource, RemoteOrder, RemotePosition, SourceMap};

/// Reads each exchange account and folds what it finds into the shared
/// [`Ledger`].
pub struct AccountSync {
    ledger: Arc<Ledger>,
    sources: SourceMap,
    redis: Option<RedisHandle>,
    metrics: Arc<Metrics>,
    audit: Arc<AuditSink>,
    /// One reconcile at a time per exchange.
    gates: HashMap<ExchangeName, tokio::sync::Mutex<()>>,
    /// Orders that left the book by a route that did not say how much of
    /// them filled; looked up on the next round.
    unclassified: Mutex<Vec<(ExchangeName, Gone)>>,
}

impl AccountSync {
    pub fn new(
        ledger: Arc<Ledger>,
        sources: SourceMap,
        redis: Option<RedisHandle>,
        metrics: Arc<Metrics>,
        audit: Arc<AuditSink>,
    ) -> Self {
        let gates = sources
            .keys()
            .map(|ex| (*ex, tokio::sync::Mutex::new(())))
            .collect();
        Self {
            ledger,
            sources,
            redis,
            metrics,
            audit,
            gates,
            unclassified: Mutex::new(Vec::new()),
        }
    }

    /// True when `ex` is reconciled against the exchange: sync is switched
    /// on and the exchange has an account reader.
    pub fn covers(&self, cfg: &PretradeConfig, ex: ExchangeName) -> bool {
        cfg.sync.enabled && self.sources.contains_key(&ex)
    }

    /// When the last snapshot of `ex` that was applied had been started.
    pub fn synced_at(&self, ex: ExchangeName) -> Option<Instant> {
        self.ledger.local().account(ex).and_then(|a| a.synced_at)
    }

    /// Queue orders that were released without knowing how much of them
    /// filled; the next round asks the exchange.
    pub fn look_up_later(&self, gone: Vec<(ExchangeName, Gone)>) {
        self.unclassified
            .lock()
            .expect("unclassified poisoned")
            .extend(gone);
    }
}
