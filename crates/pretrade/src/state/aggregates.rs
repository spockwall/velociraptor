//! The totals the stateful rules read off the [`LocalState`].

use protocol::orders::Side;
use protocol::ExchangeName;

use super::{LocalState, OrderState, TrackedOrder};

impl LocalState {
    fn of<'a>(
        &'a self,
        ex: ExchangeName,
        symbol: Option<&'a str>,
    ) -> impl Iterator<Item = &'a TrackedOrder> {
        self.orders
            .values()
            .filter(move |o| o.exchange == ex && symbol.is_none_or(|s| o.symbol == s))
    }

    /// Orders that occupy the book (or may): resting orders in any state.
    pub fn open_count(&self, ex: ExchangeName, symbol: Option<&str>) -> u32 {
        self.of(ex, symbol).filter(|o| o.rests).count() as u32
    }

    pub fn open_notional(&self, ex: ExchangeName, symbol: Option<&str>) -> f64 {
        self.of(ex, symbol)
            .filter(|o| o.rests)
            .map(TrackedOrder::remaining_notional)
            .sum::<f64>()
            + 0.0
    }

    /// Collateral every unfinished BUY can still spend.
    pub fn buy_commitment(&self, ex: ExchangeName) -> f64 {
        self.of(ex, None)
            .filter(|o| o.side == Side::Buy)
            .map(TrackedOrder::remaining_notional)
            .sum::<f64>()
            + 0.0
    }

    /// Shares every unfinished BUY on `symbol` can still acquire.
    pub fn buy_pending_shares(&self, ex: ExchangeName, symbol: &str) -> f64 {
        self.of(ex, Some(symbol))
            .filter(|o| o.side == Side::Buy)
            .map(TrackedOrder::remaining_shares)
            .sum::<f64>()
            + 0.0
    }

    /// Shares held: the exchange's figure plus fills it may not show yet.
    pub fn held(&self, ex: ExchangeName, symbol: &str) -> f64 {
        let Some(a) = self.accounts.get(&ex) else {
            return 0.0;
        };
        let delta: f64 = a
            .fills
            .iter()
            .filter(|f| f.symbol == symbol)
            .map(|f| {
                if f.side == Side::Buy {
                    f.shares
                } else {
                    -f.shares
                }
            })
            .sum::<f64>()
            + 0.0;
        (a.positions.get(symbol).copied().unwrap_or(0.0) + delta).max(0.0)
    }

    /// Collateral free to commit: the exchange's balance, less BUY fills it
    /// may not show yet, less what unfinished BUYs can still spend. SELL
    /// proceeds are not added back until the exchange reports them.
    pub fn available_balance(&self, ex: ExchangeName) -> Option<f64> {
        let a = self.accounts.get(&ex)?;
        let unsettled: f64 = a
            .fills
            .iter()
            .filter(|f| f.side == Side::Buy)
            .map(|f| f.collateral)
            .sum::<f64>()
            + 0.0;
        Some(a.balance? - unsettled - self.buy_commitment(ex))
    }

    /// Value of held positions at their marks plus the BUY commitment.
    pub fn exposure(&self, ex: ExchangeName) -> f64 {
        let Some(a) = self.accounts.get(&ex) else {
            return self.buy_commitment(ex);
        };
        let mut symbols: Vec<&String> = a.positions.keys().collect();
        symbols.extend(a.fills.iter().map(|f| &f.symbol));
        symbols.sort();
        symbols.dedup();
        let held: f64 = symbols
            .into_iter()
            .map(|s| self.held(ex, s) * a.marks.get(s).copied().unwrap_or(1.0))
            .sum::<f64>()
            + 0.0;
        held + self.buy_commitment(ex)
    }

    /// BUY collateral spent on Unix day `day`.
    pub fn spent(&mut self, ex: ExchangeName, day: i64) -> f64 {
        let a = self.account_mut(ex);
        a.roll_day(day);
        a.spent
    }

    /// Per-state order counts for `ex`: (pending, live, unknown).
    pub fn state_counts(&self, ex: ExchangeName) -> (i64, i64, i64) {
        let mut c = (0, 0, 0);
        for o in self.of(ex, None) {
            match o.state {
                OrderState::Pending => c.0 += 1,
                OrderState::Live => c.1 += 1,
                OrderState::Unknown => c.2 += 1,
            }
        }
        c
    }

    /// Symbols with a resting order on `ex`.
    pub fn open_symbols(&self, ex: ExchangeName) -> Vec<String> {
        let mut v: Vec<String> = self.of(ex, None).map(|o| o.symbol.clone()).collect();
        v.sort();
        v.dedup();
        v
    }
}
