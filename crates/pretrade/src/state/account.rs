//! What is known about one exchange account.

use std::collections::HashMap;
use std::time::Instant;

use protocol::orders::Side;

/// A fill the executor knows about that an exchange snapshot may not show
/// yet.
#[derive(Debug, Clone)]
pub struct FillDelta {
    pub at: Instant,
    pub symbol: String,
    pub side: Side,
    pub shares: f64,
    pub collateral: f64,
}

#[derive(Debug, Default)]
pub struct Account {
    /// Start time of the last snapshot that was applied.
    pub synced_at: Option<Instant>,
    pub balance: Option<f64>,
    pub positions: HashMap<String, f64>,
    /// Value per share used for exposure; 1.0 when nothing better is known.
    pub marks: HashMap<String, f64>,
    pub fills: Vec<FillDelta>,
    /// Unix day the spend counter belongs to, and BUY collateral spent in it.
    pub spend_day: i64,
    pub spent: f64,
    pub spend_seeded: bool,
    /// Symbols seen recently; their positions are refreshed every round.
    pub active: HashMap<String, Instant>,
    pub rounds: u64,
}

impl Account {
    /// Start a new spend day when the date changed.
    pub fn roll_day(&mut self, day: i64) {
        if self.spend_day != day {
            self.spend_day = day;
            self.spent = 0.0;
            self.spend_seeded = false;
        }
    }
}
