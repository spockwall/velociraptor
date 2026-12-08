//! What a reconcile round reads from an exchange.
//!
//! Kept apart from `RestOrderClient`: that trait acts on orders, this one
//! only observes the account. An exchange without an `AccountSource` gets
//! no reconciliation and its stateful rules run on local statekeeping alone.

use async_trait::async_trait;
use protocol::orders::Side;

/// One order as the exchange reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteOrder {
    pub id: String,
    pub symbol: String,
    pub side: Side,
    pub px: f64,
    /// Original size in shares.
    pub qty: f64,
    /// Shares matched so far.
    pub filled: f64,
    /// True while the order is on the book.
    pub open: bool,
}

/// A held position found by discovery.
#[derive(Debug, Clone, PartialEq)]
pub struct RemotePosition {
    pub symbol: String,
    pub shares: f64,
    /// The exchange's own valuation per share, when it gives one.
    pub mark: Option<f64>,
}

/// Read-only view of one exchange account. Errors are plain strings: the
/// caller only logs them and treats the round as failed.
#[async_trait]
pub trait AccountSource: Send + Sync {
    /// Every order currently on the book for the account.
    async fn open_orders(&self) -> Result<Vec<RemoteOrder>, String>;
    /// One order by exchange id; `None` when the exchange does not know it.
    async fn order(&self, id: &str) -> Result<Option<RemoteOrder>, String>;
    /// Collateral held, in currency units. Not reduced by open orders.
    async fn collateral_balance(&self) -> Result<f64, String>;
    /// Shares held of one token.
    async fn token_balance(&self, symbol: &str) -> Result<f64, String>;
    /// Every non-empty position. May lag by seconds; used for discovery,
    /// not for gating.
    async fn held_positions(&self) -> Result<Vec<RemotePosition>, String>;
    /// Collateral spent on BUY fills since `since_unix_secs`.
    async fn spend_since(&self, since_unix_secs: i64) -> Result<f64, String>;
    /// The exchange id an order sent under `client_oid` has, when it can be
    /// computed without the exchange's answer. Lets an order whose request
    /// timed out be looked up directly.
    fn order_id_for(&self, _client_oid: &str) -> Option<String> {
        None
    }
}

/// The account readers, one per exchange that has one.
pub type SourceMap =
    std::collections::HashMap<protocol::ExchangeName, std::sync::Arc<dyn AccountSource>>;
