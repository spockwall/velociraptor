//! `Executor` — orchestrator that owns all per-request state and
//! implements every capability trait. The ZMQ `Gateway` becomes a thin
//! adapter that calls [`Executor::handle_one`].
//!
//! Per-request flow (straight-line, named helpers — see Plan §A):
//!
//! ```text
//!   decode → log_request → idem_lookup
//!         → kill_switch?  → pretrade.admit?
//!         → dispatch
//!         → pretrade.settle + update_registry
//!         → log_response  + idem_stash
//! ```
//!
//! Pretrade is the **only** subsystem that can reject on pre-trade grounds.
//! Everything else around dispatch is state-maintenance.

use crate::control::{ControlCallbacks, ControlState, ShutdownState};
use crate::gateway::ClientMap;
use crate::ops::{AuditSink, Metrics};
use crate::pretrade::{is_definitive_rejection, Pretrade, SourceMap};
use crate::registry::OrderRegistry;
use crate::rest::{CancelOutcome, RestOrderClient};
use crate::traits::{Audit, Dispatch, Gated, Idempotent, Meter, Registry};
use async_trait::async_trait;
use protocol::orders::{
    OrderAction, OrderError, OrderRequest, OrderResponse, OrderResult, OrderStatus,
};
use protocol::ExchangeName;
use redis_client::RedisHandle;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::warn;

/// Everything the executor needs at construction time.
pub struct ExecutorBuild {
    pub clients: ClientMap,
    pub audit: Arc<AuditSink>,
    pub metrics: Arc<Metrics>,
    pub control: Arc<ControlState>,
    pub shutdown: Arc<ShutdownState>,
    pub redis: Option<RedisHandle>,
    pub config_path: PathBuf,
    /// Exchanges whose account the pre-trade module reconciles against.
    /// An exchange left out runs its stateful rules on local data only.
    pub sources: SourceMap,
}

pub struct Executor {
    clients: ClientMap,
    audit: Arc<AuditSink>,
    metrics: Arc<Metrics>,
    control: Arc<ControlState>,
    shutdown: Arc<ShutdownState>,
    pretrade: Arc<Pretrade>,
    registry: OrderRegistry,
    /// Path the pretrade gate is (re)loaded from — the sibling `pretrade.yaml` next to
    /// the `--config` file (e.g. `configs/<label>/config.yaml` → `…/pretrade.yaml`).
    pretrade_config_path: PathBuf,
}

/// The pretrade file lives alongside the main config: `<config dir>/pretrade.yaml`.
/// Both startup seeding and hot-reload read from here, so they always agree.
pub fn pretrade_path_for(config_path: &std::path::Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("pretrade.yaml")
}

impl Executor {
    pub fn new(b: ExecutorBuild) -> Self {
        Self {
            clients: b.clients,
            audit: b.audit.clone(),
            metrics: b.metrics.clone(),
            control: b.control,
            shutdown: b.shutdown,
            pretrade: Arc::new(Pretrade::new(
                b.sources,
                b.redis,
                b.metrics.clone(),
                b.audit.clone(),
            )),
            registry: OrderRegistry::default(),
            pretrade_config_path: pretrade_path_for(&b.config_path),
        }
    }

    /// Path the pretrade gate loads from (sibling `pretrade.yaml`). Used by the binary
    /// to seed the gate at startup before the first hot-reload.
    pub fn pretrade_config_path(&self) -> &std::path::Path {
        &self.pretrade_config_path
    }

    /// Load the pretrade config from `pretrade_config_path` and make it the active
    /// one.
    ///
    /// A missing file leaves the current limits in place (at start-up: the
    /// module disabled). A file that exists but does not parse or validate,
    /// or that is enabled without an entry for an exchange this executor
    /// trades on, is an error and changes nothing: a misspelt limit must not silently
    /// switch a rule off. The caller decides what an error means — the
    /// binary refuses to start, a hot reload keeps the previous limits.
    pub fn load_pretrade_config(&self) -> Result<(), String> {
        let path = self.pretrade_config_path.to_string_lossy().to_string();
        let text = match std::fs::read_to_string(&self.pretrade_config_path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::warn!("executor: no pretrade config at {path}; limits unchanged");
                return Ok(());
            }
            Err(e) => return Err(format!("{path}: {e}")),
        };
        let cfg =
            ::pretrade::PretradeConfig::from_yaml(&text).map_err(|e| format!("{path}: {e}"))?;
        // An exchange this executor trades on but the file does not list
        // would run with no limits; refuse the file instead.
        cfg.ensure_covers(&self.exchanges())
            .map_err(|e| format!("{path}: {e}"))?;
        tracing::info!(
            "executor: pretrade config loaded from {path} (enabled={}, sync={})",
            cfg.enabled,
            cfg.sync.enabled
        );
        self.pretrade.set_config(cfg);
        Ok(())
    }

    /// The pre-trade module: its gate is on the order path here; its
    /// account sync (`pretrade().sync()`) is started by the binary.
    pub fn pretrade(&self) -> &Arc<Pretrade> {
        &self.pretrade
    }

    /// Exposed for the boot-time reconcile in `bin/executor.rs`.
    pub fn registry(&self) -> &OrderRegistry {
        &self.registry
    }
    pub fn clients(&self) -> &ClientMap {
        &self.clients
    }
    pub fn audit(&self) -> &Arc<AuditSink> {
        &self.audit
    }
    pub fn control(&self) -> &Arc<ControlState> {
        &self.control
    }
    pub fn shutdown(&self) -> &Arc<ShutdownState> {
        &self.shutdown
    }
    pub fn exchanges(&self) -> Vec<ExchangeName> {
        self.clients.keys().copied().collect()
    }

    /// One-shot boot path: replay the on-disk audit log to repopulate the
    /// `OrderRegistry` with anything we placed before the restart.
    pub async fn rehydrate_registry(&self, audit_dir: &std::path::Path) {
        self.registry.rehydrate_from_audit(audit_dir).await;
    }

    /// Per-request orchestrator. Option-C straight-line, with each step
    /// as a named helper on `&self`.
    pub async fn handle_request(&self, payload: &[u8]) -> OrderResponse {
        // 1. Decode.
        let req: OrderRequest = match rmp_serde::from_slice(payload) {
            Ok(r) => r,
            Err(e) => {
                warn!("executor: decode failed: {e}");
                return OrderResponse {
                    req_id: 0,
                    result: Err(OrderError::Internal {
                        message: format!("decode: {e}"),
                    }),
                };
            }
        };

        // 2. Audit request (always — even rejected paths leave a trace).
        self.audit_request(&req).await;

        // 3. Idempotency replay.
        if let Some(cached) = self.idem_lookup(&req) {
            return OrderResponse {
                req_id: req.req_id,
                result: cached.result,
            };
        }

        // 4. Operational gate (kill / pause / deadman). Cancels pass.
        if self.is_blocked(&req) && !is_cancel(&req.action) {
            let resp = OrderResponse {
                req_id: req.req_id,
                result: Err(OrderError::KillSwitch),
            };
            self.audit_response(req.req_id, &resp.result, true).await;
            return resp;
        }

        // 5. Pre-trade (the only pretrade rejection point). A pass
        //    reserves what the order needs until step 7 settles it.
        let admit_started = std::time::Instant::now();
        let admitted = self.pretrade.admit(&req).await;
        self.metrics
            .pretrade_admit_seconds
            .observe(admit_started.elapsed().as_secs_f64());
        let reservation = match admitted {
            Ok(r) => r,
            Err(reject) => {
                self.inc_pretrade_rejection(reject.rule);
                let resp = OrderResponse {
                    req_id: req.req_id,
                    result: Err(OrderError::PretradeRejected {
                        rule: reject.rule.to_string(),
                        detail: reject.detail,
                    }),
                };
                self.audit_response(req.req_id, &resp.result, true).await;
                self.idem_stash(&req, &resp);
                return resp;
            }
        };
        // `mode: observe`: the order goes out, the broken rule is reported.
        // The audit write is fsynced, so it runs off the order path.
        for reject in reservation.would_reject() {
            self.metrics
                .pretrade_would_reject_total
                .with_label_values(&[reject.rule])
                .inc();
            warn!(
                req_id = req.req_id,
                rule = reject.rule,
                detail = %reject.detail,
                "pretrade (observe): order breaks a rule, sent anyway"
            );
            let audit = self.audit.clone();
            let detail = serde_json::json!({
                "req_id": req.req_id,
                "exchange": req.exchange.to_str(),
                "rule": reject.rule,
                "detail": reject.detail,
            });
            tokio::spawn(async move {
                audit.log_synthetic("pretrade_would_reject", detail).await;
            });
        }

        // 6. Dispatch to the exchange.
        let (result, cancelled) = self.dispatch(&req).await;
        let resp = OrderResponse {
            req_id: req.req_id,
            result: result.clone(),
        };

        // 7. State maintenance (always — even on dispatch errors so the
        //    registry/audit can witness the failure).
        let settle_started = std::time::Instant::now();
        self.pretrade.settle(reservation, &req, &result);
        self.metrics
            .pretrade_settle_seconds
            .observe(settle_started.elapsed().as_secs_f64());
        if let Some(outcome) = &cancelled {
            self.pretrade.on_cancel(req.exchange, outcome);
        }
        if matches!((&req.action, &result), (OrderAction::CancelAll, Ok(_))) {
            self.registry.reset_for_exchange(req.exchange);
        }
        self.update_registry(&req, &result);
        let critical = matches!(
            &result,
            Err(OrderError::ExchangeRejected { .. } | OrderError::Internal { .. })
        );
        self.audit_response(req.req_id, &result, critical).await;
        self.idem_stash(&req, &resp);

        resp
    }
}

pub fn is_cancel(a: &OrderAction) -> bool {
    matches!(
        a,
        OrderAction::Cancel { .. } | OrderAction::CancelAll | OrderAction::CancelMarket { .. }
    )
}

// ───── trait impls ──────────────────────────────────────────────────────────

#[async_trait]
impl Audit for Executor {
    async fn audit_request(&self, req: &OrderRequest) {
        self.audit.log_request(req).await;
    }
    async fn audit_response(
        &self,
        req_id: u64,
        result: &Result<OrderResult, OrderError>,
        critical: bool,
    ) {
        self.audit.log_response(req_id, result, critical).await;
    }
}

impl Idempotent for Executor {
    fn idem_lookup(&self, req: &OrderRequest) -> Option<OrderResponse> {
        let key = match &req.action {
            OrderAction::Place(p) => &p.client_oid,
            // PlaceBatch is treated as one transaction keyed by the
            // first leg's client_oid (same as the old gateway).
            OrderAction::PlaceBatch { orders } => orders.first().map(|o| &o.client_oid)?,
            _ => return None,
        };
        // A definitive rejection is recorded (for the registry and audit)
        // but not replayed: the order never reached the book, so a retry
        // with the same `client_oid` must be sent, not answered from cache.
        self.registry
            .lookup_idem(key)
            .filter(|cached| !matches!(&cached.result, Err(e) if is_definitive_rejection(e)))
    }
    fn idem_stash(&self, req: &OrderRequest, response: &OrderResponse) {
        // PlaceBatch is recorded leg-by-leg inside `record`, so we just
        // pass through.
        self.registry.record(req, response);
    }
}

impl Registry for Executor {
    fn update_registry(&self, _req: &OrderRequest, result: &Result<OrderResult, OrderError>) {
        // For terminal Cancel results, mark the targeted entry terminal.
        if let Ok(OrderResult::Ack(ack)) = result {
            if matches!(
                ack.status,
                OrderStatus::Canceled
                    | OrderStatus::Filled
                    | OrderStatus::Rejected
                    | OrderStatus::Expired
            ) {
                self.registry.mark_terminal(&ack.client_oid, ack.status);
            }
        }
    }
}

impl Gated for Executor {
    fn is_blocked(&self, req: &OrderRequest) -> bool {
        self.control.is_blocked(req.exchange)
    }
}

#[async_trait]
impl Dispatch for Executor {
    async fn dispatch(
        &self,
        req: &OrderRequest,
    ) -> (Result<OrderResult, OrderError>, Option<CancelOutcome>) {
        let client = match self.clients.get(&req.exchange) {
            Some(c) => c.clone(),
            None => {
                let err = OrderError::Internal {
                    message: format!("no client configured for {}", req.exchange),
                };
                return (Err(err), None);
            }
        };
        dispatch_action(&*client, &req.action).await
    }
}

async fn dispatch_action(
    client: &dyn RestOrderClient,
    action: &OrderAction,
) -> (Result<OrderResult, OrderError>, Option<CancelOutcome>) {
    // A cancel reports how many orders it removed; the ids go back to the
    // caller of `dispatch` so the pre-trade module can release them.
    let cancelled = |r: Result<CancelOutcome, OrderError>| match r {
        Ok(o) => (Ok(OrderResult::CancelCount { count: o.count() }), Some(o)),
        Err(e) => (Err(e), None),
    };
    let result = match action {
        OrderAction::Cancel { exchange_oid } => {
            return cancelled(client.cancel(exchange_oid).await)
        }
        OrderAction::CancelAll => return cancelled(client.cancel_all().await),
        OrderAction::CancelMarket { symbol } => {
            return cancelled(client.cancel_market(symbol).await)
        }
        OrderAction::Place(p) => client.place(p).await.map(OrderResult::Ack),
        OrderAction::PlaceBatch { orders } => client
            .place_batch(orders)
            .await
            .map(|results| OrderResult::BatchAck { results }),
        OrderAction::Update {
            client_oid,
            exchange_oid,
            new_px,
            new_qty,
        } => client
            .update(client_oid, exchange_oid, *new_px, *new_qty)
            .await
            .map(OrderResult::Ack),
        OrderAction::Heartbeat => client.heartbeat().await.map(OrderResult::HeartbeatOk),
    };
    (result, None)
}

impl Meter for Executor {
    fn inc_pretrade_rejection(&self, rule: &str) {
        self.metrics
            .pretrade_rejections_total
            .with_label_values(&[rule])
            .inc();
    }
}

// ───── control-plane callback bridge ────────────────────────────────────────

/// Wrapper that lets [`crate::control::run_watcher`] call back into the
/// executor without taking a direct `Arc<Executor>` (keeps the control
/// thread genuinely standalone — it only sees a trait).
pub struct ExecutorControlCallbacks {
    pub executor: Arc<Executor>,
}

#[async_trait]
impl ControlCallbacks for ExecutorControlCallbacks {
    async fn cancel_all_now(&self) {
        let exchanges: Vec<_> = self.executor.exchanges();
        for ex in exchanges {
            if let Some(client) = self.executor.clients.get(&ex) {
                match client.cancel_all().await {
                    Ok(outcome) => {
                        self.executor.pretrade.on_cancel(ex, &outcome);
                        self.executor
                            .audit
                            .log_synthetic(
                                "cancel_all_fired",
                                serde_json::json!({ "exchange": ex.to_str(), "count": outcome.count() }),
                            )
                            .await;
                    }
                    Err(e) => {
                        self.executor
                            .audit
                            .log_synthetic(
                                "cancel_all_error",
                                serde_json::json!({
                                    "exchange": ex.to_str(),
                                    "error": format!("{e:?}"),
                                }),
                            )
                            .await;
                    }
                }
            }
            self.executor.registry.reset_for_exchange(ex);
        }
    }

    async fn reload_config(&self) {
        // Re-read the dedicated pretrade file (sibling `pretrade.yaml`); the rest of the
        // unified config is not hot-reloadable. A file that does not load
        // leaves the previous limits active.
        if let Err(e) = self.executor.load_pretrade_config() {
            tracing::error!(
                "executor: pretrade config reload refused, keeping previous limits: {e}"
            );
            self.executor
                .audit
                .log_synthetic("pretrade_reload_failed", serde_json::json!({ "error": e }))
                .await;
        }
    }
}

// Silence an unused-import warning if HashSet only used in tests later.
#[allow(dead_code)]
fn _anchor(_: HashSet<String>) {}
