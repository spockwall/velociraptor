//! Rolling submission windows for the rate rules.

use std::collections::VecDeque;
use std::time::Instant;

use protocol::ExchangeName;

use super::{LocalState, RATE_WINDOW};

/// A rate window is kept per symbol (`Some`) and per exchange (`None`).
pub(super) type WindowKey = (ExchangeName, Option<String>);
/// Submission times within the window, each with its notional.
pub(super) type Window = VecDeque<(Instant, f64)>;

/// Counts returned by [`LocalState::record_rate`], each including the order being
/// recorded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    pub symbol_orders: u32,
    pub account_orders: u32,
    pub account_notional: f64,
}

impl LocalState {
    /// Record one submission and return the rolling-minute counts.
    pub fn record_rate(
        &mut self,
        ex: ExchangeName,
        symbol: &str,
        notional: f64,
        now: Instant,
    ) -> Rates {
        let mut push = |key: (ExchangeName, Option<String>)| {
            let dq = self.windows.entry(key).or_default();
            dq.push_back((now, notional));
            while dq
                .front()
                .is_some_and(|(t, _)| now.saturating_duration_since(*t) > RATE_WINDOW)
            {
                dq.pop_front();
            }
            (dq.len() as u32, dq.iter().map(|(_, n)| n).sum::<f64>())
        };
        let (symbol_orders, _) = push((ex, Some(symbol.to_string())));
        let (account_orders, account_notional) = push((ex, None));
        Rates {
            symbol_orders,
            account_orders,
            account_notional,
        }
    }
}
