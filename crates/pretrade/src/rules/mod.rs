//! The rules. Three groups, checked in this order:
//!
//! 1. [`stateless`] — depend only on the order (and a reference price).
//! 2. [`rate`] — depend on what the executor itself submitted recently.
//! 3. [`stateful`] — depend on orders, positions and balance as the
//!    [`LocalState`](crate::state::LocalState) has them.
//!
//! Every rule is a pure function: it takes the limit, the order and the
//! figures it needs, and returns `Ok(())` or the [`Rejection`] that names it.
//! A rule whose limit is unset passes. Each group also has one function
//! that runs its rules in order and stops at the first failure
//! ([`stateless::check`], [`rate::check`], [`stateful::check`]).
//!
//! Nothing here keeps state. The only types are the verdict ([`Rejection`])
//! and two plain values describing the order being checked
//! ([`OrderSize`], [`ReferencePrice`]).
//!
//! - [`order`]     — what an order amounts to: [`size_order`], [`rests`]
//! - [`stateless`] — sides, kinds, tifs, quantity, notional, price
//! - [`rate`]      — orders and notional per rolling minute
//! - [`stateful`]  — open orders, position, exposure, balance, daily spend

pub mod order;
pub mod rate;
pub mod stateful;
pub mod stateless;

pub use order::{rests, size_order, OrderSize, ReferencePrice};

/// A refusal: the rule that fired and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Rejection {
    pub rule: &'static str,
    pub detail: String,
    /// True when the verdict rests on exchange state, so a fresh reconcile
    /// could change it.
    pub is_stateful: bool,
}

impl Rejection {
    pub fn new(rule: &'static str, detail: String, is_stateful: bool) -> Self {
        Self {
            rule,
            detail,
            is_stateful,
        }
    }
}

/// `Ok` when `ok`, else a [`Rejection`] for `rule`. `detail` is only built on
/// failure.
pub(crate) fn ensure(
    ok: bool,
    rule: &'static str,
    detail: impl FnOnce() -> String,
) -> Result<(), Rejection> {
    if ok {
        Ok(())
    } else {
        Err(Rejection::new(rule, detail(), false))
    }
}

/// As [`ensure`], for a verdict that rests on exchange state.
pub(crate) fn ensure_stateful(
    ok: bool,
    rule: &'static str,
    detail: impl FnOnce() -> String,
) -> Result<(), Rejection> {
    if ok {
        Ok(())
    } else {
        Err(Rejection::new(rule, detail(), true))
    }
}
