//! Per-exchange REST order client trait + factory.
//!
//! The only concrete implementation today is `polymarket.rs`. The
//! `RestOrderClient` trait is the single surface the ZMQ gateway dispatches
//! against — every `OrderAction` variant maps to exactly one trait method.

pub mod kalshi;
pub mod polymarket;
pub mod retry;

use async_trait::async_trait;
use protocol::orders::{HeartbeatAck, OrderAck, OrderError, OrderStatus, PlaceOne};

/// Resolved target/strike price for one market. Whichever fields the upstream
/// returns are populated; absent fields are `None`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TargetPrice {
    /// Single strike (Polymarket `line`, Kalshi `strike_value`).
    pub line: Option<f64>,
    /// Lower bound for range markets (Polymarket `lowerBound`, Kalshi `floor_strike`).
    pub lower: Option<f64>,
    /// Upper bound for range markets (Polymarket `upperBound`, Kalshi `cap_strike`).
    pub upper: Option<f64>,
}

/// What a cancel request removed from the book.
///
/// `canceled` holds the exchange ids that were on the book and are now
/// gone. `not_canceled` holds ids the exchange refused, with its reason;
/// on Polymarket that means the order was already filled or cancelled.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CancelOutcome {
    pub canceled: Vec<String>,
    pub not_canceled: Vec<(String, String)>,
}

impl CancelOutcome {
    pub fn one(exchange_oid: &str) -> Self {
        Self {
            canceled: vec![exchange_oid.to_string()],
            not_canceled: Vec::new(),
        }
    }
    /// Orders actually removed; what `CancelCount` reports.
    pub fn count(&self) -> u32 {
        self.canceled.len() as u32
    }
}

/// REST order client surface. One implementor per exchange.
#[async_trait]
pub trait RestOrderClient: Send + Sync {
    async fn place(&self, o: &PlaceOne) -> Result<OrderAck, OrderError>;
    async fn place_batch(
        &self,
        os: &[PlaceOne],
    ) -> Result<Vec<Result<OrderAck, OrderError>>, OrderError>;
    async fn update(
        &self,
        client_oid: &str,
        exchange_oid: &str,
        new_px: Option<f64>,
        new_qty: Option<f64>,
    ) -> Result<OrderAck, OrderError>;
    async fn cancel(&self, exchange_oid: &str) -> Result<CancelOutcome, OrderError>;
    async fn cancel_all(&self) -> Result<CancelOutcome, OrderError>;
    async fn cancel_market(&self, symbol: &str) -> Result<CancelOutcome, OrderError>;
    async fn get_order(&self, exchange_oid: &str) -> Result<OrderStatus, OrderError>;
    async fn get_orders(&self) -> Result<Vec<OrderAck>, OrderError>;
    async fn order_status(&self, exchange_oid: &str) -> Result<OrderStatus, OrderError>;
    async fn heartbeat(&self) -> Result<HeartbeatAck, OrderError>;
}
