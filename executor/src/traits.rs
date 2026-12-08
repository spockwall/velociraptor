//! Capability traits implemented by [`crate::executor::Executor`].
//!
//! The order-handling code (`Executor::handle_one`) calls `self.foo(...)`
//! and only requires that `Self: Audit + Idempotent + Gated + Dispatch + ...`
//! — so the per-request logic is testable against any composition of
//! impls. Today there is exactly one composition: `Executor`.
//!
//! Each trait covers one operational concern. The split mirrors the
//! state-maintenance steps inside `handle_one`:
//!
//! - [`Audit`]      — append-only log of every request + response
//! - [`Idempotent`] — `client_oid` replay short-circuit
//! - [`Registry`]   — update the shared order registry post-dispatch
//! - [`Gated`]      — operational gate (kill-switch / pause / deadman)
//! - [`Dispatch`]   — actually send the order to the exchange REST client
//! - [`Meter`]      — metrics counters
//!
//! Pre-trade is not a trait here: it is the self-contained
//! [`crate::pretrade::Pretrade`] module, which `handle_one` calls directly.

use crate::rest::CancelOutcome;
use async_trait::async_trait;
use protocol::orders::{OrderError, OrderRequest, OrderResponse, OrderResult};

#[async_trait]
pub trait Audit: Send + Sync {
    async fn audit_request(&self, req: &OrderRequest);
    async fn audit_response(
        &self,
        req_id: u64,
        result: &Result<OrderResult, OrderError>,
        critical: bool,
    );
}

pub trait Idempotent: Send + Sync {
    /// Returns a cached response if `req` is a retry of a still-tracked
    /// Place / Cancel.
    fn idem_lookup(&self, req: &OrderRequest) -> Option<OrderResponse>;
    /// Records `(req, response)` in the registry so a later retry hits.
    fn idem_stash(&self, req: &OrderRequest, response: &OrderResponse);
}

pub trait Registry: Send + Sync {
    /// Post-dispatch bookkeeping: bump open-order counts, mark entries
    /// terminal if the response says so, etc.
    fn update_registry(&self, req: &OrderRequest, result: &Result<OrderResult, OrderError>);
}

pub trait Gated: Send + Sync {
    /// `true` when the executor must reject this `req` for operational
    /// reasons (kill / pause / deadman / per-exchange kill). Cancel-class
    /// actions ignore this gate.
    fn is_blocked(&self, req: &OrderRequest) -> bool;
}

#[async_trait]
pub trait Dispatch: Send + Sync {
    /// Forward `req` to the configured REST client. Returns the answer for
    /// the caller plus, for a cancel action that succeeded, which exchange
    /// ids it removed from the book.
    async fn dispatch(
        &self,
        req: &OrderRequest,
    ) -> (Result<OrderResult, OrderError>, Option<CancelOutcome>);
}

pub trait Meter: Send + Sync {
    fn inc_pretrade_rejection(&self, rule: &str);
}
