//! Pre-trade limits for the executor: the config (`configs/<env>/pretrade.yaml`),
//! the local state the limits are checked against, and the checks.
//!
//! ```yaml
//! enabled: true                  # false: the whole module is inert
//! sync:
//!   enabled: true
//!   interval_secs: 5
//! exchanges:
//!   polymarket:
//!     account: { max_open_orders: 20, min_free_balance: 10 }   # exchange-wide
//!     default: { max_qty: 100, max_notional: 500 }             # per symbol
//!     symbols:
//!       "12345...": { max_qty: 50 }
//! ```
//!
//! Every limit is optional: an unset field disables that rule for its scope.
//! A symbol override is merged field by field over the exchange `default`.
//! Unknown keys are rejected, so a misspelt limit fails the load instead of
//! silently disabling the rule. Exchange keys are [`protocol::ExchangeName`]
//! values, so a misspelt exchange fails the same way.
//!
//! While `enabled` is true, every exchange the executor trades on must have
//! an entry under `exchanges`; a missing one fails the load
//! ([`PretradeConfig::ensure_covers`]). An exchange that should trade with
//! no limits is listed with an empty entry: `kalshi: {}`.
//!
//! - [`configs`] — the structs of the document; [`PretradeConfig`] is the root
//! - [`state`]   — [`LocalState`]: the local record of orders, positions, balance
//!   and submission rates the stateful rules read
//! - [`rules`]   — the checks themselves, in three stages
//! - [`utils`]   — the [`Validate`] trait and the range checks behind it
//!
//! The crate does no I/O. Reading the exchange and folding what it says
//! into the [`LocalState`] is the executor's job (`executor/src/pretrade/sync/`).
//!
//! Tests live in `tests/` and use only the public API.

pub mod configs;
pub mod rules;
pub mod state;
pub mod utils;

pub use configs::{
    AccountLimits, ExchangePretrade, Mode, PretradeConfig, PretradeLimits, StalePolicy, SyncConfig,
};
pub use rules::Rejection;
pub use state::{LocalState, OrderKey, OrderState};
pub use utils::Validate;
