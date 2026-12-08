//! Pre-trade: the only place an order is refused on pre-trade grounds.
//!
//! The limits, the local state and the rules themselves live in the
//! `pretrade` crate, which does no I/O. This module runs them inside the
//! executor, in two halves that share one [`Ledger`]:
//!
//! ```text
//!   order path ─▶ gate ──────────┐
//!                 admit          │ writes what the executor did
//!                 settle         ▼
//!                 on_cancel   Ledger (config + LocalState, one lock)
//!                                ▲
//!   exchange ───▶ sync ──────────┘ writes what the exchange reports
//!                 reconcile rounds
//!                 user events
//! ```
//!
//! | file / dir    | content                                                    |
//! |---------------|------------------------------------------------------------|
//! | this file     | [`Pretrade`]: builds both halves; inspection for tests     |
//! | [`gate`]      | `admit` / `settle` / `on_cancel` on the order path         |
//! | [`ledger`]    | [`Ledger`]: the active config and the local state          |
//! | [`reference`] | the reference price read from Redis                        |
//! | [`sync`]      | [`AccountSync`]: reconcile rounds and user events          |
//!
//! The gate is local: besides the reference price it causes one request
//! only, the extra reconcile round before a stateful rule refuses an order.
//!
//! `pretrade.yaml` switches everything on (`enabled`) and sets every limit.
//! With `enabled: false` `admit` passes everything and the sync idles.

mod gate;
mod ledger;
mod reference;
pub mod sync;

use crate::ops::{AuditSink, Metrics};
use ::pretrade::state::{unix_day, OrderKey};
use ::pretrade::PretradeConfig;
use protocol::ExchangeName;
use redis_client::RedisHandle;
use std::sync::Arc;

pub use ::pretrade::{OrderState, Rejection};
pub use gate::is_definitive_rejection;
pub use ledger::Ledger;
pub(crate) use reference::reference_price;
pub use sync::{
    AccountSource, AccountSync, Applied, Effect, OrderEvent, RemoteOrder, RemotePosition, SourceMap,
};

/// What `admit` hands back for `settle`: one entry per order leg, `None`
/// where nothing was reserved (gate off, action that is not a `Place`).
#[derive(Debug, Default)]
pub struct Reservation {
    legs: Vec<Option<OrderKey>>,
    would_reject: Vec<Rejection>,
}

impl Reservation {
    /// Rules the order broke while the gate was in `observe` mode: it was
    /// let through and tracked all the same. Empty in `enforce` mode.
    pub fn would_reject(&self) -> &[Rejection] {
        &self.would_reject
    }
}

/// The executor's pre-trade module: the gate on the order path, plus the
/// [`AccountSync`] that keeps the gate's local state in step with each exchange.
/// Both work on the one [`Ledger`] built here.
pub struct Pretrade {
    ledger: Arc<Ledger>,
    sync: Arc<AccountSync>,
    redis: Option<RedisHandle>,
}

impl Pretrade {
    /// `sources` decides which exchanges are reconciled: one without an
    /// [`AccountSource`] runs its stateful rules on local statekeeping alone.
    pub fn new(
        sources: SourceMap,
        redis: Option<RedisHandle>,
        metrics: Arc<Metrics>,
        audit: Arc<AuditSink>,
    ) -> Self {
        let ledger = Arc::new(Ledger::new(metrics.clone()));
        let sync = Arc::new(AccountSync::new(
            ledger.clone(),
            sources,
            redis.clone(),
            metrics,
            audit,
        ));
        Self {
            ledger,
            sync,
            redis,
        }
    }

    /// The account sync: its tasks are started from here, and tests drive
    /// rounds and events through it.
    pub fn sync(&self) -> &Arc<AccountSync> {
        &self.sync
    }

    pub fn config(&self) -> Arc<PretradeConfig> {
        self.ledger.config()
    }

    /// Replace the active limits. The local state is kept.
    pub fn set_config(&self, cfg: PretradeConfig) {
        self.ledger.set_config(cfg);
    }

    // ── inspection (metrics, tests) ─────────────────────────────────────

    /// Resting orders tracked on `(ex, symbol)`, or on all of `ex`.
    pub fn open_orders(&self, ex: ExchangeName, symbol: Option<&str>) -> u32 {
        self.ledger.local().open_count(ex, symbol)
    }

    /// State of the order sent under `client_oid`, while it is tracked.
    pub fn order_state(&self, ex: ExchangeName, client_oid: &str) -> Option<OrderState> {
        self.ledger
            .local()
            .orders()
            .find(|(_, o)| o.exchange == ex && o.client_oid.as_deref() == Some(client_oid))
            .map(|(_, o)| o.state)
    }

    /// Collateral free to commit on `ex`, when the balance is known.
    pub fn available_balance(&self, ex: ExchangeName) -> Option<f64> {
        self.ledger.local().available_balance(ex)
    }

    /// Shares held of `symbol` plus what open BUYs can still acquire.
    pub fn position(&self, ex: ExchangeName, symbol: &str) -> f64 {
        let b = self.ledger.local();
        b.held(ex, symbol) + b.buy_pending_shares(ex, symbol)
    }

    /// BUY collateral spent today on `ex`.
    pub fn spent_today(&self, ex: ExchangeName) -> f64 {
        self.ledger.local().spent(ex, unix_day())
    }
}
