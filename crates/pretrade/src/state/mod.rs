//! Local picture of orders, positions, balance and submission rates.
//!
//! Pure bookkeeping: nothing here talks to an exchange. Whoever owns the
//! [`LocalState`] feeds it what it learns (acks, snapshots, events) through the
//! methods below.
//!
//! Everything lives in one [`LocalState`] behind one mutex, so a check and the
//! reservation it leads to are a single step: two concurrent requests cannot
//! both pass a limit that only has room for one.
//!
//! The picture is deliberately pessimistic. An order holds its reservation
//! from the moment it passes the checks until there is evidence it is over;
//! an order whose request failed ambiguously keeps it. Limits can therefore
//! refuse an order that would have fitted, never admit one that does not.
//!
//! - [`order`]      — [`TrackedOrder`], [`OrderState`]: one order
//! - [`account`]    — [`Account`], [`FillDelta`]: one exchange account
//! - [`local_state`]       — [`LocalState`] and the life cycle of an order in it
//! - [`aggregates`] — the totals the stateful rules read
//! - [`rates`]      — [`Rates`] and the rolling submission windows

pub mod account;
pub mod aggregates;
pub mod local_state;
pub mod order;
pub mod rates;

use std::time::Duration;

pub use account::{Account, FillDelta};
pub use local_state::LocalState;
pub use order::{OrderState, TrackedOrder};
pub use rates::Rates;

/// Rolling window for the rate rules.
pub const RATE_WINDOW: Duration = Duration::from_secs(60);
/// How long a finished order's id is remembered, so a snapshot taken before
/// it finished cannot bring it back.
pub(crate) const TOMBSTONE_TTL: Duration = Duration::from_secs(120);
/// A symbol stays in the position-refresh set this long after its last order.
pub const SYMBOL_ACTIVE: Duration = Duration::from_secs(1800);

/// Handle of one tracked order, valid until the order is released.
pub type OrderKey = u64;

/// Unix day number (UTC) for "now".
pub fn unix_day() -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    secs.div_euclid(86_400)
}
