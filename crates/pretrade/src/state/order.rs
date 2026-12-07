//! One tracked order.

use std::time::Instant;

use protocol::orders::Side;
use protocol::ExchangeName;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderState {
    /// Passed the checks and was sent; no answer yet.
    Pending,
    /// On the book.
    Live,
    /// The request failed without saying whether the order was accepted.
    Unknown,
}

#[derive(Debug, Clone)]
pub struct TrackedOrder {
    pub exchange: ExchangeName,
    pub symbol: String,
    pub client_oid: Option<String>,
    pub exchange_oid: Option<String>,
    pub side: Side,
    /// Size in shares and the collateral that size stands for.
    pub shares: f64,
    pub notional: f64,
    pub filled: f64,
    /// False for IOC / FOK: such an order never occupies the book.
    pub rests: bool,
    pub state: OrderState,
    pub sent_at: Instant,
    /// Last time an ack or a snapshot said something about this order. A
    /// snapshot started before this moment cannot overrule it.
    pub last_evidence_at: Instant,
}

impl TrackedOrder {
    pub(crate) fn remaining_fraction(&self) -> f64 {
        if self.shares <= 0.0 {
            return 0.0;
        }
        (1.0 - self.filled / self.shares).clamp(0.0, 1.0)
    }
    pub fn remaining_shares(&self) -> f64 {
        self.shares * self.remaining_fraction()
    }
    pub fn remaining_notional(&self) -> f64 {
        self.notional * self.remaining_fraction()
    }
    /// Collateral per share.
    pub fn px(&self) -> f64 {
        if self.shares > 0.0 {
            self.notional / self.shares
        } else {
            0.0
        }
    }
}
